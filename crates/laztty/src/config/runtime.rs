use anyhow::{Context, Result, anyhow, bail};
use rquickjs::loader::{ImportAttributes, Loader, Resolver};
use rquickjs::{CatchResultExt, Ctx, Error, Function, Module, Runtime, module::Declared};
use std::{
    cell::RefCell,
    fs,
    path::{Path, PathBuf},
    rc::Rc,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use swc_common::{
    GLOBALS, Globals, SourceMap,
    errors::{DiagnosticBuilder, Emitter, HANDLER, Handler},
    sync::Lrc,
};
use swc_ts_fast_strip::{Mode, Options, operate};

use super::ConfigModule;

const API: &str = "laztty";
const INTERNAL_API: &str = "laztty:internal";
const CONFIG_DIRECTORY: &str = "__lazttyConfigDir";
const EVALUATION_TIME: Duration = Duration::from_millis(500);

pub(super) fn evaluate(
    path: &Path,
    source: &str,
    startup: bool,
) -> Result<(String, Vec<ConfigModule>, Option<PaneTitleFormatter>)> {
    let path = std::path::absolute(path)?;
    let directory = path.parent().context("config path has no parent")?;
    let filename = path.to_str().context("config path must be valid UTF-8")?;
    let script = transpile(filename, source)?;
    let api = transpile(INTERNAL_API, include_str!("../api.ts"))?;

    let runtime = Runtime::new()?;
    runtime.set_memory_limit(32 * 1024 * 1024);
    runtime.set_max_stack_size(256 * 1024);
    let context = rquickjs::Context::full(&runtime)?;
    let modules = Rc::new(RefCell::new(Vec::new()));
    let clock = Arc::new(Mutex::new(EvaluationClock {
        deadline: Instant::now() + EVALUATION_TIME,
        interrupted: false,
    }));
    runtime.set_loader(
        ModuleResolver {
            directory: directory.to_owned(),
            clock: clock.clone(),
        },
        ModuleLoader {
            modules: modules.clone(),
            clock: clock.clone(),
        },
    );
    let interrupt_clock = clock.clone();
    runtime.set_interrupt_handler(Some(Box::new(move || {
        let mut clock = interrupt_clock.lock().expect("evaluation clock");
        clock.interrupted = clock.interrupted || Instant::now() >= clock.deadline;
        clock.interrupted
    })));

    let result = context.with(|ctx| {
        let result = (|| {
            ctx.globals()
                .set(CONFIG_DIRECTORY, directory.to_string_lossy().as_ref())?;
            let (api, initialized) = Module::declare(ctx.clone(), INTERNAL_API, api)?.eval()?;
            initialized.finish::<()>()?;
            ctx.globals().remove(CONFIG_DIRECTORY)?;

            Module::evaluate(ctx.clone(), filename, script)?.finish::<()>()?;
            let finish: Function<'_> = api.get("finishConfig")?;
            finish.call::<_, String>((startup,))
        })();
        result.catch(&ctx).map_err(|error| anyhow!("{error}"))
    });
    if clock.lock().expect("evaluation clock").interrupted {
        bail!("TypeScript configuration evaluation timed out");
    }
    let modules = std::mem::take(&mut *modules.borrow_mut());
    let json = result?;
    let enabled = context.with(|ctx| ctx.globals().contains_key("__lazttyFormatPaneTitle"))?;
    let formatter = enabled.then(|| PaneTitleFormatter {
        context,
        clock,
        previous: None,
    });
    Ok((json, modules, formatter))
}

pub struct PaneTitleFormatter {
    context: rquickjs::Context,
    clock: Arc<Mutex<EvaluationClock>>,
    previous: Option<(u64, Arc<laztty_core::UserVars>, String, String)>,
}

impl PaneTitleFormatter {
    pub fn title(&mut self, pane: u64, frame: &laztty_core::Frame) -> &str {
        let stale = self.previous.as_ref().is_none_or(|(id, vars, title, _)| {
            *id != pane
                || title != &frame.title
                || (!Arc::ptr_eq(vars, &frame.user_vars) && vars != &frame.user_vars)
        });
        if stale {
            *self.clock.lock().expect("evaluation clock") = EvaluationClock {
                deadline: Instant::now() + EVALUATION_TIME,
                interrupted: false,
            };
            let formatted = self
                .context
                .with(|ctx| -> Result<String> {
                    let json = serde_json::to_vec(&*frame.user_vars)?;
                    let vars = ctx.json_parse(json)?;
                    let callback: Function = ctx.globals().get("__lazttyFormatPaneTitle")?;
                    callback
                        .call((vars, frame.title.as_str(), pane.to_string()))
                        .catch(&ctx)
                        .map_err(|err| anyhow!("{err}"))
                })
                .unwrap_or_else(|_| frame.title.clone());
            self.previous = Some((
                pane,
                frame.user_vars.clone(),
                frame.title.clone(),
                formatted,
            ));
        }
        &self.previous.as_ref().unwrap().3
    }
}

struct EvaluationClock {
    deadline: Instant,
    interrupted: bool,
}

fn exclude_host_time<T>(clock: &Mutex<EvaluationClock>, operation: impl FnOnce() -> T) -> T {
    let start = Instant::now();
    let result = operation();
    clock.lock().expect("evaluation clock").deadline += start.elapsed();
    result
}

struct ModuleResolver {
    directory: PathBuf,
    clock: Arc<Mutex<EvaluationClock>>,
}

impl Resolver for ModuleResolver {
    fn resolve<'js>(
        &mut self,
        _ctx: &Ctx<'js>,
        base: &str,
        name: &str,
        _attributes: Option<ImportAttributes<'js>>,
    ) -> rquickjs::Result<String> {
        if name == API || (base == API && name == INTERNAL_API) {
            return Ok(name.to_owned());
        }
        let failed = |message: &str| Error::new_resolving_message(base, name, message);
        if !(name.starts_with("./") || name.starts_with("../"))
            || !Path::new(name)
                .extension()
                .and_then(|extension| extension.to_str())
                .is_some_and(|extension| extension.eq_ignore_ascii_case("ts"))
        {
            return Err(failed("use a relative .ts import or import from 'laztty'"));
        }
        let parent = Path::new(base)
            .parent()
            .ok_or_else(|| failed("module has no parent directory"))?;
        let path = exclude_host_time(&self.clock, || {
            let path = std::path::absolute(parent.join(name))?;
            if !path
                .canonicalize()?
                .starts_with(self.directory.canonicalize()?)
            {
                return Err(failed("module is outside the configuration directory"));
            }
            Ok(path)
        })?;
        path.into_os_string()
            .into_string()
            .map_err(|_| failed("module path must be valid UTF-8"))
    }
}

struct ModuleLoader {
    modules: Rc<RefCell<Vec<ConfigModule>>>,
    clock: Arc<Mutex<EvaluationClock>>,
}

impl Loader for ModuleLoader {
    fn load<'js>(
        &mut self,
        ctx: &Ctx<'js>,
        name: &str,
        _attributes: Option<ImportAttributes<'js>>,
    ) -> rquickjs::Result<Module<'js, Declared>> {
        if name == API {
            return Module::declare(
                ctx.clone(),
                name,
                "export { laztty } from 'laztty:internal';",
            );
        }
        let path = Path::new(name);
        let (source, script) = exclude_host_time(&self.clock, || {
            let source = fs::read_to_string(path)
                .map_err(|error| Error::new_loading_message(name, error.to_string()))?;
            let script = transpile(name, &source)
                .map_err(|error| Error::new_loading_message(name, error.to_string()))?;
            Ok::<_, Error>((source, script))
        })?;
        self.modules.borrow_mut().push(ConfigModule {
            path: path.to_owned(),
            source,
        });
        Module::declare(ctx.clone(), name, script)
    }
}

fn transpile(filename: &str, source: &str) -> Result<String> {
    let source_map = Lrc::new(SourceMap::default());
    let handler = Handler::with_emitter(
        false,
        false,
        Box::new(Diagnostics {
            source_map: source_map.clone(),
            messages: Vec::new(),
        }),
    );
    let result = GLOBALS.set(&Globals::default(), || {
        HANDLER.set(&handler, || {
            operate(
                &source_map,
                &handler,
                source.trim_start_matches('\u{feff}').to_owned(),
                Options {
                    module: Some(true),
                    filename: Some(filename.to_owned()),
                    mode: Mode::Transform,
                    ..Options::default()
                },
            )
        })
    });
    match result {
        Ok(output) => Ok(output.code),
        Err(error) => {
            let diagnostics = handler.take_diagnostics();
            if diagnostics.is_empty() {
                return Err(error.into());
            }
            bail!("{}", diagnostics.join("\n"));
        }
    }
}

struct Diagnostics {
    source_map: Lrc<SourceMap>,
    messages: Vec<String>,
}

impl Emitter for Diagnostics {
    fn emit(&mut self, diagnostic: &mut DiagnosticBuilder<'_>) {
        let message = diagnostic.message();
        let message = if let Some(span) = diagnostic.span.primary_span() {
            let location = self.source_map.lookup_char_pos(span.lo());
            format!(
                "{}:{}:{}: {message}",
                location.file.name,
                location.line,
                location.col_display + 1
            )
        } else {
            message
        };
        self.messages.push(message);
    }

    fn take_diagnostics(&mut self) -> Vec<String> {
        std::mem::take(&mut self.messages)
    }
}
