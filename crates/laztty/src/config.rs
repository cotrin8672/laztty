use anyhow::{Context, Result, bail, ensure};
use laztty_core::{KeyModifiers, Rgb};
use laztty_session::SshHost;
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    num::NonZeroU16,
    path::{Component, Path, PathBuf},
    time::Duration,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;

mod lua;
pub(crate) use lua::ShellHandlers;

pub(crate) const SHELL_CALLBACKS_PER_WAKE: usize = 16;
pub(crate) const SHELL_CALLBACK_BUDGET: Duration = Duration::from_millis(4);

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub default_prog: Option<Vec<String>>,
    pub launch_menu: Vec<LaunchCommand>,
    #[serde(deserialize_with = "deserialize_color_output")]
    pub color_output: Option<laztty_core::ColorOutput>,
    pub font: Option<String>,
    pub font_size: Option<f32>,
    pub font_zoom_factor: Option<f64>,
    pub synthetic_bold: bool,
    pub window_decorations: Option<Decorations>,
    pub window_background_opacity: Option<f32>,
    pub backdrop_toggle_opacity: Option<f32>,
    pub win32_system_backdrop: Option<Backdrop>,
    pub colors: Colors,
    pub clipboard_read: ClipboardReadPolicy,
    pub keys: Vec<Binding>,
    pub key_tables: HashMap<String, Vec<Binding>>,
    pub leader: Option<Leader>,
    pub report_unmodified_auxiliary_buttons: Option<bool>,
    pub start_maximized: bool,
    /// Retained for Lua configuration compatibility under `deny_unknown_fields`;
    /// ignored by the renderer after the bottom status bar was removed.
    #[allow(dead_code)]
    pub show_status_line: bool,
    pub status_line: crate::status_line::StatusLineOptions,
    pub webview: Option<GridWebViewConfig>,
    pub initial_cols: Option<u16>,
    pub initial_rows: Option<u16>,
    pub default_cursor_style: CursorStyle,
    pub cursor_blink_rate: Option<u32>,
    pub kitty_graphics: laztty_core::KittyGraphicsOptions,
    #[serde(skip)]
    pub(crate) shell_handlers: ShellHandlers,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GridWebViewConfig {
    pub html: PathBuf,
    #[serde(default)]
    pub column: u16,
    #[serde(default)]
    pub row: u16,
    pub columns: NonZeroU16,
    pub rows: NonZeroU16,
}

/// Whether a program in the focused pane may read the clipboard with OSC 52.
#[derive(Default, Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ClipboardReadPolicy {
    /// Ask in a dialog for each query.
    #[default]
    Ask,
    /// Answer without asking.
    Allow,
    /// Never answer.
    Deny,
}

#[derive(Default, Clone, Copy, Deserialize)]
pub enum CursorStyle {
    #[default]
    BlinkingBlock,
    SteadyBlock,
    BlinkingBar,
    SteadyBar,
    BlinkingUnderline,
    SteadyUnderline,
}
impl CursorStyle {
    pub fn terminal(self) -> (laztty_core::CursorShape, bool) {
        use laztty_core::CursorShape::*;
        match self {
            Self::BlinkingBlock => (Block, true),
            Self::SteadyBlock => (Block, false),
            Self::BlinkingBar => (Beam, true),
            Self::SteadyBar => (Beam, false),
            Self::BlinkingUnderline => (Underline, true),
            Self::SteadyUnderline => (Underline, false),
        }
    }
}

fn deserialize_color_output<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<Option<laztty_core::ColorOutput>, D::Error> {
    use laztty_core::ColorOutput;
    let setting = String::deserialize(deserializer)?;
    match setting.as_str() {
        "auto" => Ok(Some(ColorOutput::Auto)),
        "always" => Ok(Some(ColorOutput::Always)),
        "never" => Ok(Some(ColorOutput::Never)),
        _ => Err(serde::de::Error::custom(
            "color_output expects 'auto', 'always', or 'never'",
        )),
    }
}

#[derive(Deserialize)]
pub enum Decorations {
    #[serde(rename = "RESIZE")]
    Resize,
    #[serde(rename = "TITLE | RESIZE", alias = "TITLE|RESIZE", alias = "FULL")]
    Full,
}

#[derive(Deserialize)]
pub enum Backdrop {
    Acrylic,
    Disable,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Colors {
    foreground: Option<String>,
    background: Option<String>,
    split: Option<String>,
    pane_focus_glow: Option<String>,
    ansi: Option<[String; 8]>,
    brights: Option<[String; 8]>,
    cursor_fg: Option<String>,
    cursor_bg: Option<String>,
    cursor_border: Option<String>,
    selection_fg: Option<String>,
    selection_bg: Option<String>,
    compose_cursor: Option<String>,
}

#[derive(Default, PartialEq, Eq)]
pub struct Palette {
    pub foreground: Option<Rgb>,
    pub background: Option<Rgb>,
    pub split: Option<Rgb>,
    pane_focus_glow: Option<Rgb>,
    pub ansi: [Option<Rgb>; 16],
    pub cursor_fg: Option<Rgb>,
    pub cursor_bg: Option<Rgb>,
    pub cursor_border: Option<Rgb>,
    pub selection_fg: Option<Rgb>,
    pub selection_bg: Option<Rgb>,
    pub compose_cursor: Option<Rgb>,
}

impl Palette {
    pub fn pane_focus_glow(&self) -> Rgb {
        self.pane_focus_glow
            .unwrap_or(laztty_render::DEFAULT_PANE_FOCUS_GLOW)
    }
}

pub(crate) fn parse_rgb(s: &str) -> Result<Rgb> {
    ensure!(
        s.len() == 7 && s.starts_with('#') && s[1..].bytes().all(|c| c.is_ascii_hexdigit()),
        "invalid color {s:?}, expected #RRGGBB"
    );
    let n = u32::from_str_radix(&s[1..], 16)?;
    Ok(Rgb {
        r: (n >> 16) as u8,
        g: (n >> 8) as u8,
        b: n as u8,
    })
}

impl Colors {
    pub fn palette(self) -> Result<Palette> {
        let mut palette = Palette {
            foreground: self.foreground.as_deref().map(parse_rgb).transpose()?,
            background: self.background.as_deref().map(parse_rgb).transpose()?,
            split: self.split.as_deref().map(parse_rgb).transpose()?,
            pane_focus_glow: self.pane_focus_glow.as_deref().map(parse_rgb).transpose()?,
            cursor_fg: self.cursor_fg.as_deref().map(parse_rgb).transpose()?,
            cursor_bg: self.cursor_bg.as_deref().map(parse_rgb).transpose()?,
            cursor_border: self.cursor_border.as_deref().map(parse_rgb).transpose()?,
            selection_fg: self.selection_fg.as_deref().map(parse_rgb).transpose()?,
            selection_bg: self.selection_bg.as_deref().map(parse_rgb).transpose()?,
            compose_cursor: self.compose_cursor.as_deref().map(parse_rgb).transpose()?,
            ..Default::default()
        };
        for (start, colors) in [(0, self.ansi), (8, self.brights)] {
            if let Some(colors) = colors {
                for (i, color) in colors.into_iter().enumerate() {
                    palette.ansi[start + i] = Some(parse_rgb(&color)?);
                }
            }
        }
        Ok(palette)
    }
}

#[derive(Clone, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct LaunchCommand {
    pub label: Option<String>,
    pub args: Vec<String>,
    pub cwd: Option<PathBuf>,
}

#[derive(Clone, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct SshLaunch {
    pub host: SshHost,
}

pub(crate) enum LaunchTarget<'a> {
    Command(&'a LaunchCommand),
    Ssh(&'a SshHost),
}

#[derive(Clone, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", content = "value")]
pub enum Action {
    ShowLauncher,
    SpawnTab,
    SpawnCommandInNewTab(LaunchCommand),
    SpawnSshInNewTab(SshLaunch),
    SpawnWindow,
    SpawnCommandInNewWindow(LaunchCommand),
    SpawnSshInNewWindow(SshLaunch),
    Search,
    ClearScrollback,
    ActivateCommandPalette,
    ActivateCopyMode,
    CopyTo,
    PasteFrom,
    ScrollByPrompt(i16),
    ScrollByPage(i16),
    ScrollByLine(i16),
    SendString(String),
    SplitPane(Direction),
    ActivatePaneDirection(Direction),
    AdjustPaneSize(Direction, u16),
    /// Widen (positive) or narrow (negative) this window's tab sidebar by columns.
    AdjustSidebarWidth(i16),
    ActivateTabRelative(i32),
    ActivateTab(#[serde(deserialize_with = "deserialize_tab_index")] isize),
    CloseCurrentTab(bool),
    ActivateKeyTable(KeyTableActivation),
    PopKeyTable,
    ReleaseWebViewFocus,
    CloseCurrentPane(bool),
    ReloadConfiguration,
    DisableDefaultAssignment,
    MinimizeWindow,
    ToggleMaximizeWindow,
    CopyOrInterrupt,
    IncreaseFontSize,
    DecreaseFontSize,
    ResetFontSize,
    ToggleFullScreen,
    ToggleBackdrop,
    SetCursorColor {
        color: Option<String>,
    },
    /// A Lua function bound to a key, by its index in the loaded configuration.
    KeyCallback(usize),
}

fn deserialize_tab_index<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<isize, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum TabIndex {
        Number(isize),
        BigInt(String),
    }
    match TabIndex::deserialize(deserializer)? {
        TabIndex::Number(value) => Ok(value),
        TabIndex::BigInt(value) => value.parse().map_err(serde::de::Error::custom),
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub enum Direction {
    Left,
    Right,
    Up,
    Down,
}

impl From<Direction> for laztty_session::Direction {
    fn from(direction: Direction) -> Self {
        match direction {
            Direction::Left => Self::Left,
            Direction::Right => Self::Right,
            Direction::Up => Self::Above,
            Direction::Down => Self::Below,
        }
    }
}

#[derive(Clone, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct KeyTableActivation {
    pub name: String,
    #[serde(default = "default_true")]
    pub one_shot: bool,
}

fn default_true() -> bool {
    true
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Binding {
    key: String,
    #[serde(default)]
    mods: String,
    action: Action,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Leader {
    key: String,
    #[serde(default)]
    mods: String,
    timeout_milliseconds: Option<u32>,
}

// Kitty's modifier bits. Lock state and modifier sides do not affect bindings.
const SHIFT: u8 = 1;
const ALT: u8 = 2;
const CTRL: u8 = 4;
const SUPER: u8 = 8;
const HYPER: u8 = 16;
const META: u8 = 32;
const LEADER: u8 = 64;
type Chord = (u16, u8);

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PrintableShortcut {
    pub vk: u16,
    pub shift: bool,
    pub super_key: bool,
}

fn key_chords(name: &str, mods: &str) -> Result<Vec<Chord>> {
    let key = name.to_ascii_uppercase();
    let vk = match key.as_str() {
        s if s.len() == 1 && s.as_bytes()[0].is_ascii_alphanumeric() => u16::from(s.as_bytes()[0]),
        "ENTER" => VK_RETURN,
        "TAB" => VK_TAB,
        "ESC" | "ESCAPE" => VK_ESCAPE,
        "SPACE" => VK_SPACE,
        "INSERT" => VK_INSERT,
        "DELETE" => VK_DELETE,
        "HOME" => VK_HOME,
        "END" => VK_END,
        "BACKSPACE" => VK_BACK,
        "PAGEUP" => VK_PRIOR,
        "PAGEDOWN" => VK_NEXT,
        "UPARROW" | "UP" => VK_UP,
        "DOWNARROW" | "DOWN" => VK_DOWN,
        "LEFTARROW" | "LEFT" => VK_LEFT,
        "RIGHTARROW" | "RIGHT" => VK_RIGHT,
        "+" | "=" => VK_OEM_PLUS,
        "-" => VK_OEM_MINUS,
        "ADD" => VK_ADD,
        "SUBTRACT" => VK_SUBTRACT,
        "NUMPAD0" => VK_NUMPAD0,
        s if s.starts_with('F') => s[1..]
            .parse::<u16>()
            .ok()
            .filter(|n| (1..=24).contains(n))
            .map(|n| VK_F1 + n - 1)
            .with_context(|| format!("unsupported key {key:?}"))?,
        _ => bail!("unsupported key {key:?}"),
    };
    let mut mask = 0;
    for m in mods.split('|') {
        mask |= match m.trim().to_ascii_uppercase().as_str() {
            "" | "NONE" => 0,
            "SHIFT" => SHIFT,
            "ALT" | "M" => ALT,
            "CTRL" | "CONTROL" => CTRL,
            "SUPER" | "WIN" | "WINDOWS" => SUPER,
            "HYPER" => HYPER,
            "META" => META,
            "LEADER" => LEADER,
            _ => bail!("unsupported modifier {m:?}"),
        };
    }
    let mut chords = vec![(vk, mask)];
    match key.as_str() {
        "+" | "=" => {
            chords.extend([(VK_ADD, mask), (VK_OEM_PLUS, mask | SHIFT)]);
        }
        "-" => chords.push((VK_SUBTRACT, mask)),
        "0" => chords.push((VK_NUMPAD0, mask)),
        _ => (),
    }
    if matches!(key.as_str(), "+" | "-" | "=") {
        // SAFETY: `VkKeyScanW` accepts any UTF-16 code unit with no pointer arguments.
        let actual = unsafe { VkKeyScanW(u16::from(key.as_bytes()[0])) };
        if actual != -1 {
            // VkKeyScan flags are shift/control/alt in bits 8/9/10.
            let flags = (actual >> 8) as u8;
            let modifiers = (flags & 1) | ((flags & 2) << 1) | ((flags & 4) >> 1);
            chords.push(((actual as u16) & 255, mask | modifiers));
        }
    }
    Ok(chords)
}

fn modifier_mask(mods: KeyModifiers) -> u8 {
    (u8::from(mods.shift) * SHIFT)
        | (u8::from(mods.alt) * ALT)
        | (u8::from(mods.ctrl) * CTRL)
        | (u8::from(mods.super_key) * SUPER)
}

fn direct_over_webview(action: &Action) -> bool {
    // Let the focused page handle native clipboard shortcuts. Key callbacks
    // read the terminal pane, which a focused page is not.
    !matches!(
        action,
        Action::CopyTo | Action::CopyOrInterrupt | Action::PasteFrom | Action::KeyCallback(_)
    )
}

pub(crate) enum Shortcut {
    Pass,
    Consumed,
    Leader(std::time::Duration),
    Action(Action),
}

fn compile_bindings(bindings: Vec<Binding>, allow_leader: bool) -> Result<HashMap<Chord, Action>> {
    let mut map = HashMap::new();
    for binding in bindings {
        for chord in key_chords(&binding.key, &binding.mods)? {
            ensure!(
                allow_leader || chord.1 & LEADER == 0,
                "key table bindings cannot require LEADER"
            );
            if matches!(binding.action, Action::DisableDefaultAssignment) {
                map.remove(&chord);
            } else {
                map.insert(chord, binding.action.clone());
            }
        }
    }
    Ok(map)
}

#[derive(Clone, Default)]
pub struct KeyMap {
    bindings: HashMap<Chord, Action>,
    leader: Option<(Vec<Chord>, std::time::Duration)>,
    tables: HashMap<String, HashMap<Chord, Action>>,
}
impl KeyMap {
    #[cfg(test)]
    pub fn new(bindings: Vec<Binding>, leader: Option<Leader>) -> Result<Self> {
        Self::new_with_tables(bindings, leader, HashMap::new())
    }

    pub fn new_with_tables(
        bindings: Vec<Binding>,
        leader: Option<Leader>,
        key_tables: HashMap<String, Vec<Binding>>,
    ) -> Result<Self> {
        let map = compile_bindings(bindings, true)?;
        let mut tables = HashMap::new();
        for (name, bindings) in key_tables {
            ensure!(!name.trim().is_empty(), "key table name cannot be empty");
            tables.insert(name, compile_bindings(bindings, false)?);
        }
        for action in map
            .values()
            .chain(tables.values().flat_map(|table| table.values()))
        {
            if let Action::ActivateKeyTable(setting) = action {
                ensure!(
                    tables.contains_key(&setting.name),
                    "unknown key table {:?}",
                    setting.name
                );
            }
        }
        let leader = leader
            .map(|setting| -> Result<_> {
                let chords = key_chords(&setting.key, &setting.mods)?;
                ensure!(
                    chords[0].1 & LEADER == 0,
                    "a leader key cannot itself require LEADER"
                );
                Ok((
                    chords,
                    std::time::Duration::from_millis(u64::from(
                        setting.timeout_milliseconds.unwrap_or(1000),
                    )),
                ))
            })
            .transpose()?;
        Ok(Self {
            bindings: map,
            leader,
            tables,
        })
    }

    pub fn leader_timeout(&self, vk: u16, mods: KeyModifiers) -> Option<std::time::Duration> {
        let (chords, timeout) = self.leader.as_ref()?;
        chords
            .contains(&(vk, modifier_mask(mods)))
            .then_some(*timeout)
    }

    pub fn with_leader(&self, vk: u16, mods: KeyModifiers) -> Option<&Action> {
        self.bindings.get(&(vk, modifier_mask(mods) | LEADER))
    }
    pub fn lookup(&self, vk: u16, mods: KeyModifiers) -> Option<&Action> {
        self.bindings.get(&(vk, modifier_mask(mods)))
    }
    pub fn table_lookup(&self, name: &str, vk: u16, mods: KeyModifiers) -> Option<&Action> {
        self.tables.get(name)?.get(&(vk, modifier_mask(mods)))
    }

    pub(crate) fn webview_lookup(&self, vk: u16, mods: KeyModifiers) -> Option<&Action> {
        self.lookup(vk, mods)
            .filter(|action| direct_over_webview(action))
    }

    pub(crate) fn printable_shortcuts(
        &self,
        active: &[KeyTableActivation],
    ) -> Vec<PrintableShortcut> {
        let tables = active
            .iter()
            .filter_map(|table| self.tables.get(&table.name));
        let mut keys: Vec<_> = self
            .bindings
            .iter()
            .filter_map(|(key, action)| direct_over_webview(action).then_some(key))
            .chain(self.leader.iter().flat_map(|(chords, _)| chords))
            .chain(tables.flat_map(HashMap::keys))
            .filter_map(|&(vk, modifiers)| {
                // Printable keys with Ctrl or Alt take the native accelerator path.
                (modifiers & !(SHIFT | SUPER) == 0
                    && matches!(
                        vk,
                        0x30..=0x39 | 0x41..=0x5a | VK_SPACE | VK_OEM_PLUS | VK_OEM_MINUS
                            | VK_ADD | VK_SUBTRACT | VK_NUMPAD0
                    ))
                .then_some(PrintableShortcut {
                    vk,
                    shift: modifiers & SHIFT != 0,
                    super_key: modifiers & SUPER != 0,
                })
            })
            .collect();
        keys.sort_unstable();
        keys.dedup();
        keys
    }

    pub fn shortcut(&self, action: &Action) -> Option<String> {
        let &(vk, mask) = self
            .bindings
            .iter()
            .filter(|(_, value)| *value == action)
            .map(|(key, _)| key)
            .min_by_key(|&&(vk, mask)| {
                (
                    mask.count_ones(),
                    mask & CTRL == 0,
                    (VK_NUMPAD0..=VK_DIVIDE).contains(&vk),
                    vk,
                    mask,
                )
            })?;
        let key = Self::chord_label(vk, mask)?;
        if mask & LEADER != 0 {
            let &(prefix, modifiers) = self.leader.as_ref()?.0.first()?;
            return Some(format!("{}, {key}", Self::chord_label(prefix, modifiers)?));
        }
        Some(key)
    }

    fn chord_label(vk: u16, mask: u8) -> Option<String> {
        let mut name = [0; 64];
        // SAFETY: `MapVirtualKeyW` takes only value arguments.
        let scan = unsafe { MapVirtualKeyW(u32::from(vk), MAPVK_VK_TO_VSC_EX) };
        let extended = i32::from(scan >> 8 == 0xe0) << 24;
        // SAFETY: `name` is a 64-element UTF-16 buffer matching the length passed to `GetKeyNameTextW`.
        let len = unsafe {
            GetKeyNameTextW(
                ((scan as i32 & 0xff) << 16) | extended,
                name.as_mut_ptr(),
                name.len() as i32,
            )
        };
        if len <= 0 {
            return None;
        }
        let mut label = String::new();
        for (flag, prefix) in [
            (CTRL, "Ctrl+"),
            (ALT, "Alt+"),
            (SHIFT, "Shift+"),
            (SUPER, "Super+"),
            (HYPER, "Hyper+"),
            (META, "Meta+"),
        ] {
            if mask & flag != 0 {
                label.push_str(prefix);
            }
        }
        label.push_str(&String::from_utf16_lossy(&name[..len as usize]));
        Some(label)
    }
}

pub fn default_path() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("USERPROFILE").map(|p| PathBuf::from(p).join(".config")))?;
    Some(base.join("laztty").join("laztty.lua"))
}

pub fn bundled() -> Result<Config> {
    Ok(serde_json::from_str(include_str!("config/defaults.json"))?)
}

pub fn evaluate(path: &Path, source: &str) -> Result<Config> {
    ensure!(
        path.extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("lua")),
        "expected a .lua configuration file"
    );
    let mut cfg = lua::evaluate(path, source)?;
    if let Some(cols) = cfg.initial_cols {
        ensure!(
            (2..=32767).contains(&cols),
            "initial_cols must be between 2 and 32767"
        );
    }
    if let Some(rows) = cfg.initial_rows {
        ensure!(
            (1..=32767).contains(&rows),
            "initial_rows must be between 1 and 32767"
        );
    }
    if let Some(font) = &cfg.font {
        ensure!(!font.trim().is_empty(), "font must have a family name");
    }
    if let Some(size) = cfg.font_size {
        ensure!(
            size > 0. && size <= 256.,
            "font_size must be positive and at most 256"
        );
    }
    if let Some(factor) = cfg.font_zoom_factor {
        ensure!(
            (1.01..=2.).contains(&factor),
            "font_zoom_factor must be between 1.01 and 2"
        );
    }
    if let Some(opacity) = cfg.window_background_opacity {
        ensure!(
            (0. ..=1.).contains(&opacity),
            "window_background_opacity must be between 0 and 1"
        );
    }
    if let Some(opacity) = cfg.backdrop_toggle_opacity {
        ensure!(
            (0. ..=1.).contains(&opacity),
            "backdrop_toggle_opacity must be between 0 and 1"
        );
    }
    if let Some(webview) = &mut cfg.webview {
        let html = &webview.html;
        let relative =
            !html.has_root() && !matches!(html.components().next(), Some(Component::Prefix(_)));
        ensure!(
            (html.is_absolute() || relative)
                && !html.components().any(|part| matches!(
                    part,
                    Component::Normal(name) if name.as_encoded_bytes().contains(&b':')
                ))
                && html.extension().is_some_and(|extension| {
                    extension.eq_ignore_ascii_case("html") || extension.eq_ignore_ascii_case("htm")
                }),
            "webview.html must be a local .html or .htm file path"
        );
        let directory = path.parent().context("config path has no parent")?;
        webview.html = std::path::absolute(directory.join(html)).context("resolve webview.html")?;
    }
    if let Some(cmd) = &cfg.default_prog {
        ensure!(
            cmd.first().is_some_and(|s| !s.is_empty()),
            "default_prog must include an executable"
        );
    }
    for entry in cfg.launch_menu.iter().chain(
        cfg.keys
            .iter()
            .chain(cfg.key_tables.values().flatten())
            .filter_map(|binding| match &binding.action {
                Action::SpawnCommandInNewWindow(command)
                | Action::SpawnCommandInNewTab(command) => Some(command),
                _ => None,
            }),
    ) {
        ensure!(
            entry.args.first().is_some_and(|s| !s.trim().is_empty()),
            "launch command must include an executable"
        );
    }
    Ok(cfg)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn direct_clipboard_bindings_remain_terminal_only() {
        let keys = KeyMap::new(
            vec![
                Binding {
                    key: "c".into(),
                    mods: "Ctrl".into(),
                    action: Action::CopyOrInterrupt,
                },
                Binding {
                    key: "p".into(),
                    mods: String::new(),
                    action: Action::PasteFrom,
                },
                Binding {
                    key: "g".into(),
                    mods: String::new(),
                    action: Action::SendString("!".into()),
                },
            ],
            None,
        )
        .unwrap();
        let ctrl = KeyModifiers {
            ctrl: true,
            ..KeyModifiers::default()
        };
        assert!(matches!(
            keys.lookup(u16::from(b'C'), ctrl),
            Some(Action::CopyOrInterrupt)
        ));
        assert!(keys.webview_lookup(u16::from(b'C'), ctrl).is_none());
        assert!(
            keys.webview_lookup(u16::from(b'P'), KeyModifiers::default())
                .is_none()
        );
        let captured = keys.printable_shortcuts(&[]);
        assert!(captured.iter().any(|chord| chord.vk == u16::from(b'G')));
        assert!(!captured.iter().any(|chord| chord.vk == u16::from(b'P')));
    }

    #[test]
    fn shortcut_modifiers_remain_distinct_from_alt_and_leader() {
        let cfg = evaluate(
            Path::new("modifiers.lua"),
            r#"local laztty = require 'laztty'
            local opt, keymap, action = {}, laztty.keymap, laztty.action
            opt.leader = { key = 'g', mods = 'WIN|SHIFT' };
            keymap.set('x', action.SendString('plain'));
            keymap.set('<M-x>', action.SendString('alt'));
            keymap.set('<Meta-x>', action.SendString('meta'));
            keymap.set('<Hyper-x>', action.SendString('hyper'));
            keymap.set('<Win-x>', action.SendString('super'));
            keymap.set('<C-A-S-Super-x>', action.SendString('all'));
            keymap.set('<leader><Super-x>', action.SendString('leader-super'));
            return opt
            "#,
        )
        .unwrap();
        let keys = KeyMap::new(cfg.keys, cfg.leader).unwrap();
        let plain = KeyModifiers::default();
        let alt = KeyModifiers { alt: true, ..plain };
        let win = KeyModifiers {
            super_key: true,
            ..plain
        };
        let all = KeyModifiers {
            ctrl: true,
            alt: true,
            shift: true,
            ..win
        };
        let x = u16::from(b'X');
        for (mods, text) in [(plain, "plain"), (alt, "alt"), (win, "super"), (all, "all")] {
            let result = keys.lookup(x, mods);
            assert!(matches!(result, Some(Action::SendString(value)) if value == text));
            assert!(keys.webview_lookup(x, mods) == result);
        }
        for (mask, text) in [(META, "meta"), (HYPER, "hyper")] {
            assert!(
                matches!(keys.bindings.get(&(x, mask)), Some(Action::SendString(value)) if value == text)
            );
        }

        let prefix = u16::from(b'G');
        let shift_win = KeyModifiers { shift: true, ..win };
        assert!(keys.leader_timeout(prefix, win).is_none());
        assert!(keys.leader_timeout(prefix, shift_win).is_some());
        assert!(
            matches!(keys.with_leader(x, win), Some(Action::SendString(value)) if value == "leader-super")
        );
        assert!(keys.printable_shortcuts(&[]).contains(&PrintableShortcut {
            vk: prefix,
            shift: true,
            super_key: true,
        }));
    }

    #[test]
    fn named_key_tables_preserve_removals_and_reject_leader_chords() {
        let binding = |mods: &str, action| Binding {
            key: "F8".to_owned(),
            mods: mods.to_owned(),
            action,
        };
        let bindings = || {
            vec![
                binding("", Action::ReloadConfiguration),
                binding("", Action::DisableDefaultAssignment),
            ]
        };
        let tables = HashMap::from([("resize".to_owned(), bindings())]);
        let map = KeyMap::new_with_tables(bindings(), None, tables).unwrap();
        assert!(map.lookup(VK_F8, KeyModifiers::default()).is_none());
        assert!(
            map.table_lookup("resize", VK_F8, KeyModifiers::default())
                .is_none()
        );
        let tables = HashMap::from([(
            "resize".to_owned(),
            vec![binding("LEADER", Action::DisableDefaultAssignment)],
        )]);
        let error = KeyMap::new_with_tables(Vec::new(), None, tables)
            .err()
            .unwrap();
        assert_eq!(
            error.to_string(),
            "key table bindings cannot require LEADER"
        );
    }

    #[test]
    fn shortcuts_are_opt_in() {
        let cfg = bundled().unwrap();
        let map = KeyMap::new_with_tables(cfg.keys, cfg.leader, cfg.key_tables).unwrap();
        assert!(map.bindings.is_empty() && map.tables.is_empty() && map.leader.is_none());
        let guide = include_str!("../../../guide/docs/config/keys.md");
        let source = guide
            .split_once("```lua")
            .unwrap()
            .1
            .split_once("```")
            .unwrap()
            .0;
        let cfg = evaluate(Path::new("keys.lua"), source).unwrap();
        let map = KeyMap::new(cfg.keys, cfg.leader).unwrap();
        assert_eq!(map.bindings.len(), 3);
        assert!(matches!(
            map.lookup(
                u16::from(b'T'),
                KeyModifiers {
                    ctrl: true,
                    shift: true,
                    ..Default::default()
                }
            ),
            Some(Action::SpawnTab)
        ));
        assert!(matches!(
            map.lookup(VK_F8, KeyModifiers::default()),
            Some(Action::SplitPane(Direction::Right))
        ));
        assert!(matches!(
            map.lookup(VK_F9, KeyModifiers::default()),
            Some(Action::ReloadConfiguration)
        ));
    }

    #[test]
    fn lua_errors_identify_the_profile_and_bound_execution() {
        let profile = Path::new("broken.lua");
        let error = evaluate(profile, "return {").err().unwrap();
        assert!(format!("{error:#}").contains("broken.lua"));
        let error = evaluate(profile, "while true do end").err().unwrap();
        assert!(format!("{error:#}").contains("timed out"));
    }

    #[test]
    fn ssh_profile_actions_keep_the_host_alias_in_keymaps() {
        let cfg = evaluate(
            Path::new("ssh.lua"),
            r#"local l = require 'laztty'
            l.keymap.set('<F6>', l.action.SpawnSshInNewTab { host = 'tab-host' })
            l.keymap.set('<F7>', l.action.spawn_ssh_in_new_window { host = 'window-host' })
            return {}"#,
        )
        .unwrap();
        let keys = KeyMap::new(cfg.keys, cfg.leader).unwrap();
        assert!(matches!(
            keys.lookup(VK_F6, KeyModifiers::default()),
            Some(Action::SpawnSshInNewTab(launch)) if launch.host.as_str() == "tab-host"
        ));
        assert!(matches!(
            keys.lookup(VK_F7, KeyModifiers::default()),
            Some(Action::SpawnSshInNewWindow(launch)) if launch.host.as_str() == "window-host"
        ));
    }

    #[test]
    fn clipboard_read_defaults_to_asking_and_accepts_explicit_policies() {
        let policy = |source| {
            evaluate(Path::new("test.lua"), source)
                .unwrap()
                .clipboard_read
        };
        assert_eq!(policy("return {}"), ClipboardReadPolicy::Ask);
        assert_eq!(
            policy("return {clipboard_read='allow'}"),
            ClipboardReadPolicy::Allow
        );
        assert_eq!(
            policy("return {clipboard_read='deny'}"),
            ClipboardReadPolicy::Deny
        );
    }

    #[test]
    fn show_status_line_remains_accepted_for_lua_compatibility() {
        let path = Path::new("compat.lua");
        assert!(
            evaluate(path, "return { show_status_line = true }")
                .unwrap()
                .show_status_line
        );
        assert!(
            !evaluate(path, "return { show_status_line = false }")
                .unwrap()
                .show_status_line
        );
        assert!(evaluate(path, "return { show_status_line = 'yes' }").is_err());
    }

    #[test]
    fn rejects_malformed_settings_and_unsupported_actions() {
        for source in [
            "return { typo=true }",
            "return {font_size=-1}",
            "return {font_size=257}",
            "return {window_background_opacity=1.1}",
            "return {default_cursor_style='round'}",
            "return {cursor_blink_rate=0}",
            "return {colors={accent='#000000'}}",
            "return {keys={[2]={key='F8',action=require('laztty').action.SpawnTab}}}",
            "return {keys={{key='F25',action=require('laztty').action.SpawnTab}}}",
            "return {keys={{key='F8',mods='UNKNOWN',action=require('laztty').action.SpawnTab}}}",
            "return {keys={{key='F8',action=require('laztty').action.SplitPane{direction='Sideways'}}}}",
            "return {keys={{key='F8',action=require('laztty').action.SpawnSshInNewTab{host='-o'}}}}",
            "return {keys={{key='F8',action=require('laztty').action.SpawnSshInNewWindow{host='lab',args={}}}}}",
            "return 7",
            "return { default_prog={} }",
            "return { color_output='force' }",
            "return { clipboard_read='always' }",
            "return { clipboard_read=true }",
            "return {keys={{key='F1',action={kind='BadAction'}}}}",
            "local l=require 'laztty'; l.on('typo',function() end); return {}",
        ] {
            assert!(evaluate(Path::new("test.lua"), source).is_err(), "{source}");
        }
    }
}
