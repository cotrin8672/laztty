use std::{collections::BTreeMap, fmt};

use anyhow::{Result, bail};
use laztty_terminal_api::{ColorOutput, KittyGraphicsOptions};
use rune_psychoscript::{Data, HostCtx, JsFn, Val};
use serde::{
    Deserialize,
    de::{self, Deserializer, MapAccess, SeqAccess, Visitor},
};

use crate::{
    config::{
        self, Backdrop, ClipboardReadPolicy, Colors, Config, CursorStyle, Decorations,
        LaunchCommand, ProgramResume,
    },
    session_wire::{ProgramArgument, ProgramRule},
};

#[derive(Debug)]
struct DeError(String);

impl fmt::Display for DeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for DeError {}

impl de::Error for DeError {
    fn custom<T: fmt::Display>(msg: T) -> Self {
        Self(msg.to_string())
    }
}

fn prefix_path(path: &str, error: DeError) -> DeError {
    if path.is_empty() || error.0.starts_with(path) {
        error
    } else {
        DeError(format!("{path}: {}", error.0))
    }
}

fn child_path(parent: &str, key: &str) -> String {
    if parent.is_empty() {
        key.to_owned()
    } else {
        format!("{parent}.{key}")
    }
}

struct De<'a> {
    data: &'a Data,
    path: String,
}

struct SeqDe<'a> {
    iter: std::slice::Iter<'a, Data>,
    index: usize,
    path: String,
}

impl<'de, 'a> SeqAccess<'de> for SeqDe<'a> {
    type Error = DeError;

    fn next_element_seed<T: de::DeserializeSeed<'de>>(
        &mut self,
        seed: T,
    ) -> Result<Option<T::Value>, DeError> {
        let Some(item) = self.iter.next() else {
            return Ok(None);
        };
        let path = format!("{}[{}]", self.path, self.index);
        self.index += 1;
        seed.deserialize(De { data: item, path }).map(Some)
    }
}

struct MapDe<'a> {
    iter: std::collections::btree_map::Iter<'a, String, Data>,
    pending: Option<(&'a str, &'a Data)>,
    path: String,
}

impl<'de, 'a> MapAccess<'de> for MapDe<'a> {
    type Error = DeError;

    fn next_key_seed<K: de::DeserializeSeed<'de>>(
        &mut self,
        seed: K,
    ) -> Result<Option<K::Value>, DeError> {
        let Some((key, value)) = self.iter.next() else {
            return Ok(None);
        };
        self.pending = Some((key.as_str(), value));
        seed.deserialize(key.as_str().into_deserializer())
            .map(Some)
            .map_err(|error| prefix_path(&self.path, error))
    }

    fn next_value_seed<V: de::DeserializeSeed<'de>>(
        &mut self,
        seed: V,
    ) -> Result<V::Value, DeError> {
        let (key, value) = self.pending.take().expect("map key before value");
        let path = child_path(&self.path, key);
        seed.deserialize(De { data: value, path })
    }
}

use serde::de::IntoDeserializer;

impl<'de> Deserializer<'de> for De<'_> {
    type Error = DeError;

    fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, DeError> {
        let path = self.path;
        let result = match self.data {
            Data::Nil => visitor.visit_unit(),
            Data::Bool(value) => visitor.visit_bool(*value),
            Data::Integer(value) => visitor.visit_i64(*value),
            Data::Number(value) => visitor.visit_f64(*value),
            Data::String(value) => visitor.visit_str(value),
            Data::Bytes(value) => visitor.visit_bytes(value),
            Data::List(items) => visitor.visit_seq(SeqDe {
                iter: items.iter(),
                index: 0,
                path: path.clone(),
            }),
            Data::Map(map) => visitor.visit_map(MapDe {
                iter: map.iter(),
                pending: None,
                path: path.clone(),
            }),
        };
        result.map_err(|error| prefix_path(&path, error))
    }

    fn deserialize_option<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, DeError> {
        let path = self.path.clone();
        let result = if matches!(self.data, Data::Nil) {
            visitor.visit_none()
        } else {
            visitor.visit_some(self)
        };
        result.map_err(|error| prefix_path(&path, error))
    }

    fn deserialize_struct<V: Visitor<'de>>(
        self,
        _name: &'static str,
        _fields: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, DeError> {
        let header = self.path.clone();
        let path = self.path;
        let Data::Map(map) = self.data else {
            return Err(DeError(format!("{path}: expected an object")));
        };
        visitor
            .visit_map(MapDe {
                iter: map.iter(),
                pending: None,
                path,
            })
            .map_err(|error| prefix_path(&header, error))
    }

    serde::forward_to_deserialize_any! {
        bool i8 i16 i32 i64 u8 u16 u32 u64 f32 f64 char str string bytes byte_buf
        unit unit_struct newtype_struct seq tuple tuple_struct map enum identifier ignored_any
    }
}

fn decode_data<T: serde::de::DeserializeOwned>(data: &Data, path: &str) -> Result<T, String> {
    T::deserialize(De {
        data,
        path: path.to_owned(),
    })
    .map_err(|error| error.to_string())
}

const MAX_DEPTH: usize = 64;
const MAX_VALUES: usize = 65_536;

fn check_value_budget(path: &str, budget: &mut usize, depth: usize) -> Result<(), String> {
    if depth > MAX_DEPTH {
        return Err(format!("{path}: configuration is nested too deeply"));
    }
    if *budget == 0 {
        return Err(format!("{path}: too many values"));
    }
    *budget -= 1;
    Ok(())
}

fn primitive_data(value: Val) -> Option<Data> {
    if let Some(value) = value.as_bool() {
        return Some(Data::Bool(value));
    }
    if let Some(value) = value.as_i64() {
        return Some(Data::Integer(value));
    }
    value.as_f64().map(Data::Number)
}

#[derive(Default)]
pub(super) struct ConfigCallbacks {
    pub resume: Option<JsFn>,
    pub sidebar_render: Option<JsFn>,
}

pub(super) struct ScriptCallbacks {
    pub resume: Option<JsFn>,
    pub sidebar_render: Option<JsFn>,
}

fn function_data(
    ctx: &mut HostCtx<'_>,
    value: Val,
    path: &str,
    callbacks: &mut ConfigCallbacks,
    allow_functions: bool,
) -> Result<Option<Data>, String> {
    if !allow_functions {
        return Err(format!("{path}: expected a value, got function"));
    }
    match path {
        "shell.resume" => {
            callbacks.resume = JsFn::pin(ctx, value);
            return Ok(None);
        }
        "sidebar.render" => {
            callbacks.sidebar_render = JsFn::pin(ctx, value);
            return Ok(None);
        }
        _ => {}
    }
    let mut marker = std::collections::BTreeMap::new();
    marker.insert("__lazttyFunction".into(), Data::Bool(true));
    Ok(Some(Data::Map(marker)))
}

fn array_data(
    ctx: &mut HostCtx<'_>,
    value: Val,
    path: &str,
    callbacks: &mut ConfigCallbacks,
    allow_functions: bool,
    budget: &mut usize,
    depth: usize,
) -> Result<Option<Data>, String> {
    let len = ctx.array_len(value).unwrap_or(0);
    if len > *budget {
        return Err(format!("{path}: too many values"));
    }
    let mut items = Vec::with_capacity(len.min(1024));
    for index in 0..len {
        let item = ctx.array_get(value, index).unwrap_or(Val::UNDEFINED);
        let child = format!("{path}[{index}]");
        let converted = child_val_to_data(
            ctx,
            item,
            &child,
            callbacks,
            allow_functions,
            budget,
            depth + 1,
        )?
        .unwrap_or(Data::Nil);
        items.push(converted);
    }
    Ok(Some(Data::List(items)))
}

fn object_data(
    ctx: &mut HostCtx<'_>,
    value: Val,
    path: &str,
    callbacks: &mut ConfigCallbacks,
    allow_functions: bool,
    budget: &mut usize,
    depth: usize,
) -> Result<Option<Data>, String> {
    let mut entries = Vec::new();
    ctx.obj_for_each(value, |key, item| {
        if !item.is_undefined() {
            entries.push((key.to_owned(), item));
        }
    });
    if entries.len() > *budget {
        return Err(format!("{path}: too many values"));
    }
    let mut map = std::collections::BTreeMap::new();
    for (key, item) in entries {
        let child = child_path(path, &key);
        if let Some(converted) = child_val_to_data(
            ctx,
            item,
            &child,
            callbacks,
            allow_functions,
            budget,
            depth + 1,
        )? {
            map.insert(key, converted);
        }
    }
    Ok(Some(Data::Map(map)))
}

fn child_val_to_data(
    ctx: &mut HostCtx<'_>,
    value: Val,
    path: &str,
    callbacks: &mut ConfigCallbacks,
    allow_functions: bool,
    budget: &mut usize,
    depth: usize,
) -> Result<Option<Data>, String> {
    check_value_budget(path, budget, depth)?;
    if value.is_null() {
        return Err(format!("{path}: null is not a valid value"));
    }
    if value.is_undefined() {
        return Ok(Some(Data::Nil));
    }
    if let Some(data) = primitive_data(value) {
        return Ok(Some(data));
    }
    if let Some(text) = ctx.as_str(value) {
        return Ok(Some(Data::String(text)));
    }
    if ctx.is_fn(value) {
        return function_data(ctx, value, path, callbacks, allow_functions);
    }
    if ctx.is_array(value) {
        return array_data(ctx, value, path, callbacks, allow_functions, budget, depth);
    }
    if ctx.is_object(value) {
        return object_data(ctx, value, path, callbacks, allow_functions, budget, depth);
    }
    Err(format!(
        "{path}: unsupported configuration value {}",
        ctx.type_name(value)
    ))
}

/// Reads a configuration value, keeping the `shell.resume` callback out of serde data.
pub(super) fn read_config_arg(
    ctx: &mut HostCtx<'_>,
    value: Val,
) -> Result<(Data, ConfigCallbacks), String> {
    if !ctx.is_plain_object(value) {
        return Err("config expects an options object".into());
    }
    let mut callbacks = ConfigCallbacks::default();
    let mut budget = MAX_VALUES;
    let data = child_val_to_data(ctx, value, "", &mut callbacks, true, &mut budget, 0)?
        .unwrap_or(Data::Nil);
    Ok((data, callbacks))
}

pub(super) fn decode_action_arg<T: serde::de::DeserializeOwned>(
    ctx: &mut HostCtx<'_>,
    value: Val,
    path: &str,
) -> Result<T, String> {
    let mut callbacks = ConfigCallbacks::default();
    let mut budget = MAX_VALUES;
    let data = child_val_to_data(ctx, value, path, &mut callbacks, false, &mut budget, 0)?
        .unwrap_or(Data::Nil);
    decode_data(&data, path)
}

#[derive(Deserialize, Default)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
struct ScriptConfig {
    shell: Option<ShellConfig>,
    history: Option<HistoryConfig>,
    selection: Option<SelectionConfig>,
    font: Option<FontConfig>,
    window: Option<WindowConfig>,
    colors: Option<ColorsConfig>,
    cursor: Option<CursorConfig>,
    clipboard: Option<ClipboardConfig>,
    mouse: Option<MouseConfig>,
    images: Option<ImagesConfig>,
    sidebar: Option<SidebarConfig>,
    script: Option<ScriptSettings>,
}

#[derive(Deserialize, Default)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
struct ScriptSettings {
    time_limit: Option<i64>,
}

#[derive(Deserialize, Default)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
struct SidebarConfig {
    width: Option<i64>,
    render: Option<serde_json::Value>,
}

#[derive(Deserialize, Default)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
struct ShellConfig {
    program: Option<Vec<String>>,
    env: Option<BTreeMap<String, String>>,
    color_output: Option<String>,
    launch_menu: Option<Vec<LaunchConfig>>,
    resume: Option<ResumeSetting>,
}

#[derive(Deserialize, Default)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
struct LaunchConfig {
    args: Option<Vec<String>>,
    cwd: Option<String>,
    label: Option<String>,
}

enum ResumeSetting {
    Mode(String),
    Rules(ResumeRulesConfig),
}

impl<'de> Deserialize<'de> for ResumeSetting {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct SettingVisitor;

        impl<'de> Visitor<'de> for SettingVisitor {
            type Value = ResumeSetting;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a resume mode string or object")
            }

            fn visit_str<E: de::Error>(self, value: &str) -> Result<Self::Value, E> {
                Ok(ResumeSetting::Mode(value.to_owned()))
            }

            fn visit_string<E: de::Error>(self, value: String) -> Result<Self::Value, E> {
                Ok(ResumeSetting::Mode(value))
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut mode = None;
                let mut rules = None;
                while let Some(key) = map.next_key::<String>()? {
                    match key.as_str() {
                        "mode" => {
                            if mode.is_some() {
                                return Err(de::Error::duplicate_field("mode"));
                            }
                            mode = Some(map.next_value::<Option<String>>()?);
                        }
                        "rules" => {
                            if rules.is_some() {
                                return Err(de::Error::duplicate_field("rules"));
                            }
                            rules = Some(map.next_value::<Option<Vec<ResumeRuleConfig>>>()?);
                        }
                        other => {
                            return Err(de::Error::unknown_field(other, &["mode", "rules"]));
                        }
                    }
                }
                Ok(ResumeSetting::Rules(ResumeRulesConfig {
                    mode: mode.flatten(),
                    rules: rules.flatten(),
                }))
            }

            fn visit_seq<A: SeqAccess<'de>>(self, _seq: A) -> Result<Self::Value, A::Error> {
                Err(de::Error::custom("expected a resume mode string or object"))
            }
        }

        deserializer.deserialize_any(SettingVisitor)
    }
}

#[derive(Deserialize, Default)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
struct ResumeRulesConfig {
    mode: Option<String>,
    rules: Option<Vec<ResumeRuleConfig>>,
}

#[derive(Deserialize, Default)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
struct ResumeRuleConfig {
    executable: Option<String>,
    cwd_under: Option<String>,
    args: Option<Vec<ResumeArgConfig>>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum ResumeArgConfig {
    Literal(String),
    Pattern(ResumeArgType),
}

#[derive(Deserialize, Default)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
struct ResumeArgType {
    r#type: Option<String>,
}

#[derive(Deserialize, Default)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
struct FontConfig {
    family: Option<String>,
    size: Option<f64>,
    zoom_factor: Option<f64>,
    synthetic_bold: Option<bool>,
    ligatures: Option<bool>,
}

#[derive(Deserialize, Default)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
struct WindowConfig {
    cols: Option<i64>,
    rows: Option<i64>,
    start_maximized: Option<bool>,
    motion: Option<String>,
    decorations: Option<String>,
    backdrop: Option<String>,
    opacity: Option<f64>,
    toggle_opacity: Option<f64>,
    title_bar: Option<TitleBarConfig>,
}

#[derive(Deserialize, Default)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
struct TitleBarConfig {
    background: Option<String>,
    surface: Option<String>,
    accent: Option<String>,
}

#[derive(Deserialize, Default)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
struct ColorsConfig {
    foreground: Option<String>,
    background: Option<String>,
    split: Option<String>,
    pane_focus_glow: Option<String>,
    ansi: Option<Vec<String>>,
    brights: Option<Vec<String>>,
    cursor_fg: Option<String>,
    cursor_bg: Option<String>,
    cursor_border: Option<String>,
    selection_fg: Option<String>,
    selection_bg: Option<String>,
    compose_cursor: Option<String>,
}

#[derive(Deserialize, Default)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
struct CursorConfig {
    style: Option<String>,
    blink: Option<bool>,
    blink_interval: Option<i64>,
    jump_trail: Option<bool>,
}

#[derive(Deserialize, Default)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
struct ClipboardConfig {
    read: Option<String>,
    write: Option<String>,
    copy_on_select: Option<bool>,
}

#[derive(Deserialize, Default)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
struct MouseConfig {
    report_unmodified_auxiliary_buttons: Option<bool>,
    wheel_scroll_lines: Option<u16>,
}

#[derive(Deserialize, Default)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
struct ImagesConfig {
    allow_local_media: Option<bool>,
    #[serde(rename = "storageMiB")]
    storage_mib: Option<i64>,
}

#[derive(Deserialize, Default)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
struct HistoryConfig {
    lines: Option<u32>,
}

#[derive(Deserialize, Default)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
struct SelectionConfig {
    word_separators: Option<String>,
}

struct ShellPatch {
    program: Option<Vec<String>>,
    env: BTreeMap<String, String>,
    color_output: Option<ColorOutput>,
    launch_menu: Option<Vec<LaunchCommand>>,
    program_resume: Option<ProgramResume>,
    resume_callback: Option<JsFn>,
}

struct FontPatch {
    family: Option<String>,
    size: Option<f32>,
    zoom_factor: Option<f64>,
    synthetic_bold: Option<bool>,
    ligatures: Option<bool>,
}

struct WindowPatch {
    cols: Option<u16>,
    rows: Option<u16>,
    start_maximized: Option<bool>,
    disable_motion: bool,
    decorations: Option<Decorations>,
    backdrop: Option<Backdrop>,
    opacity: Option<f32>,
    toggle_opacity: Option<f32>,
    title_bar: Option<crate::status_line::StatusLineOptions>,
}

struct CursorPatch {
    style: CursorStyle,
    blink_interval: Option<u32>,
    jump_trail: Option<bool>,
}

struct ClipboardPatch {
    read: ClipboardReadPolicy,
    write: bool,
    copy_on_select: bool,
}

struct MousePatch {
    report_unmodified_auxiliary_buttons: bool,
    wheel_scroll_lines: u16,
}

#[derive(Default)]
pub(super) struct ConfigBuilder {
    shell: Option<ShellPatch>,
    terminal_settings: laztty_terminal_api::TerminalSettings,
    font: Option<FontPatch>,
    window: Option<WindowPatch>,
    colors: Option<Colors>,
    cursor: Option<CursorPatch>,
    clipboard: Option<ClipboardPatch>,
    mouse: Option<MousePatch>,
    images: Option<KittyGraphicsOptions>,
    sidebar: Option<SidebarPatch>,
    sidebar_render: Option<JsFn>,
    time_limit: Option<u32>,
}

struct SidebarPatch {
    width: u16,
}

fn convert_color_output(value: Option<String>) -> Result<Option<ColorOutput>> {
    let Some(value) = value else {
        return Ok(None);
    };
    Ok(Some(match value.as_str() {
        "auto" => ColorOutput::Auto,
        "always" => ColorOutput::Always,
        "never" => ColorOutput::Never,
        _ => bail!("shell.colorOutput expects 'auto', 'always', or 'never'"),
    }))
}

fn convert_launch_command(config: LaunchConfig) -> Result<LaunchCommand> {
    let args = config
        .args
        .ok_or_else(|| anyhow::anyhow!("shell.launchMenu.args is required"))?;
    if args.first().is_none_or(|arg| arg.trim().is_empty()) {
        bail!("launch command must include an executable");
    }
    Ok(LaunchCommand {
        label: config.label,
        args,
        cwd: config.cwd.map(Into::into),
    })
}

fn convert_resume_rules(config: ResumeRulesConfig) -> Result<ProgramResume> {
    let mode = config.mode.as_deref();
    let rules = config.rules;
    match (mode, rules) {
        (Some("off"), None) => Ok(ProgramResume::default()),
        (Some("ask"), None) => Ok(ProgramResume {
            enabled: true,
            rules: Vec::new(),
        }),
        (Some("allowlist"), Some(rules)) if rules.len() <= 64 => {
            let mut result = ProgramResume {
                enabled: true,
                rules: Vec::new(),
            };
            for rule in rules {
                let executable = rule
                    .executable
                    .filter(|value| std::path::Path::new(value).is_absolute())
                    .ok_or_else(|| {
                        anyhow::anyhow!(
                            "shell.resume requires absolute executable and cwdUnder and at most 63 args"
                        )
                    })?;
                let cwd_under = rule
                    .cwd_under
                    .filter(|value| std::path::Path::new(value).is_absolute())
                    .ok_or_else(|| {
                        anyhow::anyhow!(
                            "shell.resume requires absolute executable and cwdUnder and at most 63 args"
                        )
                    })?;
                let args = rule.args.ok_or_else(|| {
                    anyhow::anyhow!(
                        "shell.resume requires absolute executable and cwdUnder and at most 63 args"
                    )
                })?;
                if args.len() >= 64 {
                    bail!(
                        "shell.resume requires absolute executable and cwdUnder and at most 63 args"
                    );
                }
                let args = args
                    .into_iter()
                    .map(|arg| match arg {
                        ResumeArgConfig::Literal(text) => Ok(ProgramArgument::Literal(text)),
                        ResumeArgConfig::Pattern(pattern)
                            if pattern.r#type.as_deref() == Some("uuid") =>
                        {
                            Ok(ProgramArgument::Uuid)
                        }
                        ResumeArgConfig::Pattern(_) => {
                            bail!("unsupported program argument type")
                        }
                    })
                    .collect::<Result<Vec<_>>>()?;
                result.rules.push(ProgramRule {
                    image: executable,
                    args,
                    cwd_under,
                });
            }
            Ok(result)
        }
        _ => bail!("shell.resume expects 'ask', 'off', or 'allowlist' with up to 64 rules"),
    }
}

fn convert_resume(
    value: Option<ResumeSetting>,
    callback: Option<JsFn>,
) -> Result<(Option<ProgramResume>, Option<JsFn>)> {
    if callback.is_some() {
        return Ok((
            Some(ProgramResume {
                enabled: true,
                rules: Vec::new(),
            }),
            callback,
        ));
    }
    let Some(value) = value else {
        return Ok((Some(ProgramResume::default()), None));
    };
    let program_resume = match value {
        ResumeSetting::Mode(mode) => match mode.as_str() {
            "off" => ProgramResume::default(),
            "ask" => ProgramResume {
                enabled: true,
                rules: Vec::new(),
            },
            _ => bail!("shell.resume expects 'off' or 'ask'"),
        },
        ResumeSetting::Rules(config) => convert_resume_rules(config)?,
    };
    Ok((Some(program_resume), None))
}

fn validate_color(value: Option<String>, field: &str) -> Result<Option<String>> {
    if let Some(color) = &value {
        config::parse_rgb(color).map_err(|error| anyhow::anyhow!("{field}: {error}"))?;
    }
    Ok(value)
}

fn validate_color_array(value: Option<Vec<String>>, name: &str) -> Result<Option<[String; 8]>> {
    let Some(value) = value else {
        return Ok(None);
    };
    let len = value.len();
    let value: [String; 8] = value
        .try_into()
        .map_err(|_| anyhow::anyhow!("{name} must have 8 colors, got {len}"))?;
    for (index, color) in value.iter().enumerate() {
        config::parse_rgb(color).map_err(|error| anyhow::anyhow!("{name}[{index}]: {error}"))?;
    }
    Ok(Some(value))
}

fn convert_colors(config: ColorsConfig) -> Result<Colors> {
    let mut colors = Colors::default();
    colors.foreground =
        validate_color(config.foreground, "colors.foreground")?.or(colors.foreground);
    colors.background =
        validate_color(config.background, "colors.background")?.or(colors.background);
    colors.split = validate_color(config.split, "colors.split")?.or(colors.split);
    colors.pane_focus_glow =
        validate_color(config.pane_focus_glow, "colors.paneFocusGlow")?.or(colors.pane_focus_glow);
    colors.ansi = validate_color_array(config.ansi, "colors.ansi")?.or(colors.ansi);
    colors.brights = validate_color_array(config.brights, "colors.brights")?.or(colors.brights);
    colors.cursor_fg = validate_color(config.cursor_fg, "colors.cursorFg")?.or(colors.cursor_fg);
    colors.cursor_bg = validate_color(config.cursor_bg, "colors.cursorBg")?.or(colors.cursor_bg);
    colors.cursor_border =
        validate_color(config.cursor_border, "colors.cursorBorder")?.or(colors.cursor_border);
    colors.selection_fg =
        validate_color(config.selection_fg, "colors.selectionFg")?.or(colors.selection_fg);
    colors.selection_bg =
        validate_color(config.selection_bg, "colors.selectionBg")?.or(colors.selection_bg);
    colors.compose_cursor =
        validate_color(config.compose_cursor, "colors.composeCursor")?.or(colors.compose_cursor);
    Ok(colors)
}

fn parse_title_bar(config: TitleBarConfig) -> Result<crate::status_line::StatusLineOptions> {
    let mut title_bar = crate::status_line::StatusLineOptions::default();
    if let Some(color) = config.background {
        title_bar.background = config::parse_rgb(&color)
            .map_err(|error| anyhow::anyhow!("window.titleBar.background: {error}"))?;
    }
    if let Some(color) = config.surface {
        title_bar.surface = config::parse_rgb(&color)
            .map_err(|error| anyhow::anyhow!("window.titleBar.surface: {error}"))?;
    }
    if let Some(color) = config.accent {
        title_bar.accent = config::parse_rgb(&color)
            .map_err(|error| anyhow::anyhow!("window.titleBar.accent: {error}"))?;
    }
    Ok(title_bar)
}

fn parse_decorations(value: Option<String>) -> Result<Option<Decorations>> {
    let Some(value) = value else {
        return Ok(None);
    };
    Ok(Some(match value.as_str() {
        "resize" => Decorations::Resize,
        "title-resize" => Decorations::Full,
        _ => bail!("window.decorations expects 'resize' or 'title-resize'"),
    }))
}

fn parse_backdrop(value: Option<String>) -> Result<Option<Backdrop>> {
    let Some(value) = value else {
        return Ok(None);
    };
    Ok(Some(match value.as_str() {
        "acrylic" => Backdrop::Acrylic,
        "none" => Backdrop::Disable,
        _ => bail!("window.backdrop expects 'acrylic' or 'none'"),
    }))
}

fn convert_opacity(value: Option<f64>, field: &str) -> Result<Option<f32>> {
    value
        .map(|value| {
            if (0. ..=1.).contains(&value) {
                Ok(value as f32)
            } else {
                bail!("{field} must be between 0 and 1")
            }
        })
        .transpose()
}

fn convert_window(config: WindowConfig) -> Result<WindowPatch> {
    let cols = config
        .cols
        .map(|value| {
            u16::try_from(value)
                .ok()
                .filter(|value| (2..=32767).contains(value))
                .ok_or_else(|| anyhow::anyhow!("window.cols must be between 2 and 32767"))
        })
        .transpose()?;
    let rows = config
        .rows
        .map(|value| {
            u16::try_from(value)
                .ok()
                .filter(|value| (1..=32767).contains(value))
                .ok_or_else(|| anyhow::anyhow!("window.rows must be between 1 and 32767"))
        })
        .transpose()?;
    let title_bar = config.title_bar.map(parse_title_bar).transpose()?;
    Ok(WindowPatch {
        cols,
        rows,
        start_maximized: config.start_maximized,
        disable_motion: parse_policy(config.motion.as_deref(), "window.motion", "system", "off")?,
        decorations: parse_decorations(config.decorations)?,
        backdrop: parse_backdrop(config.backdrop)?,
        opacity: convert_opacity(config.opacity, "window.opacity")?,
        toggle_opacity: convert_opacity(config.toggle_opacity, "window.toggleOpacity")?,
        title_bar,
    })
}

fn convert_cursor(config: CursorConfig) -> Result<CursorPatch> {
    let style = config.style.as_deref().unwrap_or("block");
    let blink = config.blink.unwrap_or(true);
    let style = match (style, blink) {
        ("block", true) => CursorStyle::BlinkingBlock,
        ("block", false) => CursorStyle::SteadyBlock,
        ("bar", true) => CursorStyle::BlinkingBar,
        ("bar", false) => CursorStyle::SteadyBar,
        ("underline", true) => CursorStyle::BlinkingUnderline,
        ("underline", false) => CursorStyle::SteadyUnderline,
        _ => bail!("cursor.style expects 'block', 'bar', or 'underline'"),
    };
    let blink_interval = config
        .blink_interval
        .map(|value| match u32::try_from(value) {
            Ok(value) if value > 0 => Ok(value),
            _ => bail!("cursor.blinkInterval must be positive"),
        })
        .transpose()?;
    Ok(CursorPatch {
        style,
        blink_interval,
        jump_trail: config.jump_trail,
    })
}

fn convert_clipboard(config: ClipboardConfig) -> Result<ClipboardPatch> {
    let read = match config.read.as_deref() {
        None | Some("ask") => ClipboardReadPolicy::Ask,
        Some("allow") => ClipboardReadPolicy::Allow,
        Some("deny") => ClipboardReadPolicy::Deny,
        Some(_) => bail!("clipboard.read expects 'ask', 'allow', or 'deny'"),
    };
    Ok(ClipboardPatch {
        read,
        write: !parse_policy(config.write.as_deref(), "clipboard.write", "allow", "deny")?,
        copy_on_select: config.copy_on_select.unwrap_or(true),
    })
}

fn parse_policy(value: Option<&str>, field: &str, default: &str, other: &str) -> Result<bool> {
    match value {
        None => Ok(false),
        Some(value) if value == default => Ok(false),
        Some(value) if value == other => Ok(true),
        _ => bail!("{field} expects '{default}' or '{other}'"),
    }
}

fn convert_mouse(config: MouseConfig) -> Result<MousePatch> {
    let wheel_scroll_lines = config.wheel_scroll_lines.unwrap_or(3);
    anyhow::ensure!(
        (1..=100).contains(&wheel_scroll_lines),
        "mouse.wheelScrollLines must be between 1 and 100"
    );
    Ok(MousePatch {
        report_unmodified_auxiliary_buttons: config
            .report_unmodified_auxiliary_buttons
            .unwrap_or(false),
        wheel_scroll_lines,
    })
}

fn convert_images(config: ImagesConfig) -> Result<KittyGraphicsOptions> {
    let image_storage_mib = match config.storage_mib {
        None => 64,
        Some(value) => u16::try_from(value)
            .ok()
            .filter(|value| (1..=256).contains(value))
            .ok_or_else(|| anyhow::anyhow!("images.storageMiB must be between 1 and 256"))?,
    };
    Ok(KittyGraphicsOptions {
        image_storage_mib,
        allow_local_media: config.allow_local_media.unwrap_or(false),
    })
}

impl ConfigBuilder {
    fn apply_terminal_settings(
        &mut self,
        history: Option<HistoryConfig>,
        selection: Option<SelectionConfig>,
    ) -> Result<()> {
        if let Some(history) = history {
            self.terminal_settings.history_lines = history
                .lines
                .unwrap_or(laztty_terminal_api::DEFAULT_HISTORY_LINES);
        }
        if let Some(selection) = selection {
            self.terminal_settings.word_separators = selection.word_separators;
        }
        self.terminal_settings.validate()
    }

    pub(super) fn time_limit(&self) -> Option<u32> {
        self.time_limit
    }

    pub(super) fn apply(
        &mut self,
        data: &Data,
        decoded: &str,
        callbacks: ConfigCallbacks,
    ) -> Result<()> {
        let mut callbacks = callbacks;
        let config: ScriptConfig =
            decode_data(data, decoded).map_err(|error| anyhow::anyhow!(error))?;
        self.apply_terminal_settings(config.history, config.selection)?;
        if let Some(shell) = config.shell {
            if let Some(program) = &shell.program
                && program.first().is_none_or(|arg| arg.trim().is_empty())
            {
                bail!("shell.program must include an executable");
            }
            let launch_menu = shell
                .launch_menu
                .map(|items| {
                    items
                        .into_iter()
                        .map(convert_launch_command)
                        .collect::<Result<Vec<_>>>()
                })
                .transpose()?;
            let (program_resume, resume_callback) =
                convert_resume(shell.resume, callbacks.resume.take())?;
            let env = shell.env.unwrap_or_default();
            crate::session_wire::validate_shell_env(&env)?;
            self.shell = Some(ShellPatch {
                program: shell.program,
                env,
                color_output: convert_color_output(shell.color_output)?,
                launch_menu,
                program_resume,
                resume_callback,
            });
        }
        if let Some(font) = config.font {
            if let Some(family) = &font.family {
                anyhow::ensure!(
                    !family.trim().is_empty(),
                    "font.family must have a family name"
                );
            }
            if let Some(size) = font.size {
                anyhow::ensure!(
                    size > 0. && size <= 256.,
                    "font.size must be positive and at most 256"
                );
            }
            if let Some(zoom_factor) = font.zoom_factor {
                anyhow::ensure!(
                    (1.01..=2.).contains(&zoom_factor),
                    "font.zoomFactor must be between 1.01 and 2"
                );
            }
            self.font = Some(FontPatch {
                family: font.family,
                size: font.size.map(|value| value as f32),
                zoom_factor: font.zoom_factor,
                synthetic_bold: font.synthetic_bold,
                ligatures: font.ligatures,
            });
        }
        if let Some(window) = config.window {
            self.window = Some(convert_window(window)?);
        }
        if let Some(colors) = config.colors {
            self.colors = Some(convert_colors(colors)?);
        }
        if let Some(cursor) = config.cursor {
            self.cursor = Some(convert_cursor(cursor)?);
        }
        if let Some(clipboard) = config.clipboard {
            self.clipboard = Some(convert_clipboard(clipboard)?);
        }
        if let Some(mouse) = config.mouse {
            self.mouse = Some(convert_mouse(mouse)?);
        }
        if let Some(images) = config.images {
            self.images = Some(convert_images(images)?);
        }
        if let Some(script) = config.script {
            self.time_limit = match script.time_limit {
                None => None,
                Some(value) => {
                    let value = u32::try_from(value)
                        .ok()
                        .filter(|value| (5..=1000).contains(value))
                        .ok_or_else(|| {
                            anyhow::anyhow!(
                                "script.timeLimit must be an integer between 5 and 1000"
                            )
                        })?;
                    Some(value)
                }
            };
        }
        if let Some(sidebar) = config.sidebar {
            let width = match sidebar.width {
                None => 24,
                Some(value) => u16::try_from(value)
                    .ok()
                    .filter(|value| *value >= 8)
                    .ok_or_else(|| {
                        anyhow::anyhow!("sidebar.width must be an integer between 8 and 65535")
                    })?,
            };
            let Some(render) = callbacks.sidebar_render.take() else {
                bail!("sidebar.render must be a function");
            };
            self.sidebar = Some(SidebarPatch { width });
            self.sidebar_render = Some(render);
        }
        Ok(())
    }

    pub(super) fn finish(mut self) -> (Config, ScriptCallbacks) {
        let mut config = Config::default();
        let resume_callback = self
            .shell
            .as_mut()
            .and_then(|shell| shell.resume_callback.take());
        if let Some(shell) = self.shell {
            config.default_prog = shell.program.unwrap_or_else(|| vec!["nu".into()]);
            config.shell_env = shell.env;
            config.color_output = shell.color_output.unwrap_or(ColorOutput::Always);
            config.launch_menu = shell.launch_menu.unwrap_or_default();
            config.program_resume = shell.program_resume.unwrap_or_default();
        }
        if let Some(font) = self.font {
            config.font = Some(font.family.unwrap_or_else(|| "UDEV Gothic 35NFLG".into()));
            config.font_size = font.size.unwrap_or(11.0);
            config.font_zoom_factor = font.zoom_factor.unwrap_or(1.1);
            config.synthetic_bold = font.synthetic_bold.unwrap_or(true);
            config.ligatures = font.ligatures.unwrap_or(true);
        }
        if let Some(window) = self.window {
            config.initial_cols = window.cols.unwrap_or(80);
            config.initial_rows = window.rows.unwrap_or(25);
            config.start_maximized = window.start_maximized.unwrap_or(true);
            config.disable_motion = window.disable_motion;
            config.window_decorations = window.decorations.unwrap_or(Decorations::Resize);
            config.win32_system_backdrop = window.backdrop.unwrap_or(Backdrop::Acrylic);
            config.window_background_opacity = window.opacity;
            config.backdrop_toggle_opacity = window.toggle_opacity.unwrap_or(0.7);
            config.status_line = window
                .title_bar
                .unwrap_or_else(crate::status_line::StatusLineOptions::default);
        }
        if let Some(colors) = self.colors {
            config.colors = colors;
        }
        if let Some(cursor) = self.cursor {
            config.default_cursor_style = cursor.style;
            config.cursor_blink_rate = cursor.blink_interval.unwrap_or(500);
            config.cursor_jump_trail = cursor.jump_trail.unwrap_or(false);
        }
        if let Some(clipboard) = self.clipboard {
            config.clipboard_read = clipboard.read;
            config.clipboard_write = clipboard.write;
            config.copy_on_select = clipboard.copy_on_select;
        }
        if let Some(mouse) = self.mouse {
            config.report_unmodified_auxiliary_buttons = mouse.report_unmodified_auxiliary_buttons;
            config.wheel_scroll_lines = mouse.wheel_scroll_lines;
        }
        if let Some(images) = self.images {
            config.kitty_graphics = images;
        }
        if let Some(sidebar) = self.sidebar {
            config.sidebar_width = Some(sidebar.width);
        }
        config.terminal_settings = self.terminal_settings;
        (
            config,
            ScriptCallbacks {
                resume: resume_callback,
                sidebar_render: self.sidebar_render,
            },
        )
    }
}
