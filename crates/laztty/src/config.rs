use anyhow::{Context, Result, bail, ensure};
use laztty_core::{KeyModifiers, Rgb};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    num::NonZeroU16,
    path::{Component, Path, PathBuf},
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;

mod runtime;
pub use runtime::PaneTitleFormatter;

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    #[serde(skip)]
    pub pane_formatter: Option<PaneTitleFormatter>,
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
    pub keys: Vec<Binding>,
    pub key_tables: HashMap<String, Vec<Binding>>,
    pub leader: Option<Leader>,
    pub report_unmodified_auxiliary_buttons: Option<bool>,
    pub start_maximized: bool,
    pub show_status_line: bool,
    pub status_line: crate::status_line::StatusLineOptions,
    pub webview: Option<GridWebViewConfig>,
    pub initial_cols: Option<u16>,
    pub initial_rows: Option<u16>,
    pub default_cursor_style: CursorStyle,
    pub cursor_blink_rate: Option<u32>,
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
    pub ansi: [Option<Rgb>; 16],
    pub cursor_fg: Option<Rgb>,
    pub cursor_bg: Option<Rgb>,
    pub cursor_border: Option<Rgb>,
    pub selection_fg: Option<Rgb>,
    pub selection_bg: Option<Rgb>,
    pub compose_cursor: Option<Rgb>,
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
#[serde(tag = "kind", content = "value")]
pub enum Action {
    ShowLauncher,
    SpawnTab,
    SpawnCommandInNewTab(LaunchCommand),
    SpawnWindow,
    SpawnCommandInNewWindow(LaunchCommand),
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
    // Let the focused page handle native clipboard shortcuts.
    !matches!(
        action,
        Action::CopyTo | Action::CopyOrInterrupt | Action::PasteFrom
    )
}

pub(crate) enum Shortcut {
    Pass,
    Consumed,
    Leader(std::time::Duration),
    Action(Action),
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
        let mut map = HashMap::from([
            ((u16::from(b'T'), 5), Action::SpawnTab),
            ((VK_TAB, 4), Action::ActivateTabRelative(1)),
            ((VK_TAB, 5), Action::ActivateTabRelative(-1)),
            ((VK_PRIOR, 4), Action::ActivateTabRelative(-1)),
            ((VK_NEXT, 4), Action::ActivateTabRelative(1)),
            ((u16::from(b'W'), 5), Action::CloseCurrentTab(true)),
            ((u16::from(b'P'), 5), Action::ActivateCommandPalette),
            ((u16::from(b'X'), 5), Action::ActivateCopyMode),
            ((u16::from(b'F'), 5), Action::Search),
            ((u16::from(b'K'), 5), Action::ClearScrollback),
            ((u16::from(b'C'), 5), Action::CopyTo),
            ((u16::from(b'V'), 5), Action::PasteFrom),
            ((VK_INSERT, 1), Action::PasteFrom),
            ((VK_PRIOR, 5), Action::ScrollByPrompt(-1)),
            ((VK_NEXT, 5), Action::ScrollByPrompt(1)),
            ((VK_PRIOR, 1), Action::ScrollByPage(-1)),
            ((VK_NEXT, 1), Action::ScrollByPage(1)),
            ((u16::from(b'R'), 5), Action::ReloadConfiguration),
        ]);
        for digit in b'1'..=b'8' {
            map.insert(
                (u16::from(digit), 5),
                Action::ActivateTab(isize::from(digit - b'1')),
            );
        }
        map.insert((u16::from(b'9'), 5), Action::ActivateTab(-1));
        let release_modifiers = if leader.is_some() { LEADER } else { 5 };
        map.insert(
            (u16::from(b'U'), release_modifiers),
            Action::ReleaseWebViewFocus,
        );
        for binding in bindings {
            let chords = key_chords(&binding.key, &binding.mods)?;
            for chord in chords {
                if matches!(binding.action, Action::DisableDefaultAssignment) {
                    map.remove(&chord);
                } else {
                    map.insert(chord, binding.action.clone());
                }
            }
        }
        let mut tables = HashMap::new();
        for (name, bindings) in key_tables {
            ensure!(!name.trim().is_empty(), "key table name cannot be empty");
            let mut table = HashMap::new();
            for binding in bindings {
                for chord in key_chords(&binding.key, &binding.mods)? {
                    ensure!(
                        chord.1 & LEADER == 0,
                        "key table bindings cannot require LEADER"
                    );
                    if matches!(binding.action, Action::DisableDefaultAssignment) {
                        table.remove(&chord);
                    } else {
                        table.insert(chord, binding.action.clone());
                    }
                }
            }
            tables.insert(name, table);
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
        let scan = unsafe { MapVirtualKeyW(u32::from(vk), MAPVK_VK_TO_VSC_EX) };
        let extended = i32::from(scan >> 8 == 0xe0) << 24;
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
    Some(base.join("laztty").join("laztty.ts"))
}

pub struct ConfigModule {
    pub path: PathBuf,
    pub source: String,
}

pub fn evaluate(path: &Path, source: &str, startup: bool) -> Result<(Config, Vec<ConfigModule>)> {
    let (json, modules, formatter) = runtime::evaluate(path, source, startup)?;
    let mut cfg: Config = serde_json::from_str(&json)?;
    cfg.pane_formatter = formatter;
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
    Ok((cfg, modules))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn evaluate_profile(source: &str, startup: bool) -> Result<Config> {
        evaluate(Path::new("test.ts"), source, startup).map(|(cfg, _)| cfg)
    }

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
        let cfg = evaluate_profile(
            r#"import { laztty } from 'laztty';
            const { opt, keymap, action } = laztty;
            opt.leader = { key: 'g', mods: 'WIN|SHIFT' };
            keymap.set('x', action.SendString('plain'));
            keymap.set('<M-x>', action.SendString('alt'));
            keymap.set('<Meta-x>', action.SendString('meta'));
            keymap.set('<Hyper-x>', action.SendString('hyper'));
            keymap.set('<Win-x>', action.SendString('super'));
            keymap.set('<C-A-S-Super-x>', action.SendString('all'));
            keymap.set('<leader><Super-x>', action.SendString('leader-super'));
            keymap.set('<Hyper-y>', action.SendString('hyper-only'));
            keymap.set('<Meta-y>', action.SendString('meta-only'));
            "#,
            false,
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
        for (mods, text) in [(plain, "plain"), (alt, "alt"), (win, "super"), (all, "all")] {
            let x = u16::from(b'X');
            assert_eq!(keys.lookup(x, mods), Some(&Action::SendString(text.into())));
            assert_eq!(keys.webview_lookup(x, mods), keys.lookup(x, mods));
        }
        assert_eq!(
            keys.bindings.get(&(u16::from(b'X'), META)),
            Some(&Action::SendString("meta".into()))
        );
        assert_eq!(
            keys.bindings.get(&(u16::from(b'X'), HYPER)),
            Some(&Action::SendString("hyper".into()))
        );
        assert!(keys.lookup(u16::from(b'Y'), alt).is_none());
        assert!(keys.lookup(u16::from(b'Y'), win).is_none());

        let prefix = u16::from(b'G');
        let shift_win = KeyModifiers { shift: true, ..win };
        assert!(keys.leader_timeout(prefix, win).is_none());
        assert!(keys.leader_timeout(prefix, shift_win).is_some());
        assert_eq!(
            keys.with_leader(u16::from(b'X'), win),
            Some(&Action::SendString("leader-super".into()))
        );
        assert!(keys.printable_shortcuts(&[]).contains(&PrintableShortcut {
            vk: prefix,
            shift: true,
            super_key: true,
        }));
    }

    #[test]
    fn webview_config_rejects_invalid_geometry_and_targets() {
        for invalid in [
            "{ html: 'index.html', columns: 32 }",
            "{ html: 'index.html', columns: 0, rows: 8 }",
            "{ html: 'index.html', columns: 32, rows: 65536 }",
            "{ html: 'index.html', column: -1, columns: 32, rows: 8 }",
            "{ html: 'index.html', row: 1.5, columns: 32, rows: 8 }",
            "{ html: 'https://example.test/index.html', columns: 32, rows: 8 }",
            "{ html: 'C:index.html', columns: 32, rows: 8 }",
            "{ html: 'index.tsx', columns: 32, rows: 8 }",
            "{ html: 'index.html', columns: 32, rows: 8, width: 4 }",
        ] {
            let source =
                format!("import {{ laztty }} from 'laztty'; laztty.opt.webview = {invalid};");
            assert!(evaluate_profile(&source, false).is_err(), "{invalid}");
        }
    }

    #[test]
    fn new_tab_default_preserves_explicit_user_overrides() {
        let chord = KeyModifiers {
            ctrl: true,
            shift: true,
            ..Default::default()
        };
        assert!(matches!(
            KeyMap::new(Vec::new(), None)
                .unwrap()
                .lookup(u16::from(b'T'), chord),
            Some(Action::SpawnTab)
        ));
        let cfg = evaluate_profile(
            "import { laztty } from 'laztty'; laztty.keymap.set('<C-S-t>', laztty.action.ShowLauncher());",
            false,
        ).unwrap();
        assert!(matches!(
            KeyMap::new(cfg.keys, cfg.leader)
                .unwrap()
                .lookup(u16::from(b'T'), chord),
            Some(Action::ShowLauncher)
        ));
    }

    #[test]
    fn wezterm_tab_number_and_page_defaults_preserve_overrides_and_scrollback() {
        let keys = KeyMap::new(Vec::new(), None).unwrap();
        let ctrl = KeyModifiers {
            ctrl: true,
            ..Default::default()
        };
        let shifted = KeyModifiers {
            shift: true,
            ..ctrl
        };
        for digit in b'1'..=b'8' {
            assert!(matches!(keys.lookup(u16::from(digit), shifted),
                Some(Action::ActivateTab(index)) if *index == isize::from(digit - b'1')));
        }
        assert!(matches!(
            keys.lookup(u16::from(b'9'), shifted),
            Some(Action::ActivateTab(-1))
        ));
        assert!(keys.lookup(u16::from(b'1'), ctrl).is_none());
        for (vk, direction) in [(VK_PRIOR, -1), (VK_NEXT, 1)] {
            assert!(
                matches!(keys.lookup(vk, ctrl), Some(Action::ActivateTabRelative(found)) if *found == direction)
            );
            assert!(
                matches!(keys.lookup(vk, KeyModifiers {shift:true,..Default::default()}), Some(Action::ScrollByPage(found)) if i32::from(*found) == direction)
            );
            assert!(
                matches!(keys.lookup(vk, shifted), Some(Action::ScrollByPrompt(count)) if i32::from(*count) == direction)
            );
        }
        assert!(matches!(
            keys.lookup(u16::from(b'T'), shifted),
            Some(Action::SpawnTab)
        ));
        let cfg = evaluate_profile(
            r#"import { laztty } from 'laztty';
          const { keymap, action } = laztty;
          keymap.set('<C-S-1>', action.SendString('custom'));
          keymap.set('<C-S-9>', action.DisableDefaultAssignment());
          keymap.set('<C-PageUp>', action.ActivateTab(-2));
        "#,
            false,
        )
        .unwrap();
        let keys = KeyMap::new(cfg.keys, cfg.leader).unwrap();
        assert!(
            matches!(keys.lookup(u16::from(b'1'),shifted),Some(Action::SendString(value)) if value == "custom")
        );
        assert!(keys.lookup(u16::from(b'9'), shifted).is_none());
        assert!(matches!(
            keys.lookup(VK_PRIOR, ctrl),
            Some(Action::ActivateTab(-2))
        ));
    }

    #[test]
    fn typescript_tab_index_accepts_signed_integers_and_rejects_invalid_numbers() {
        let minimum = format!("{}n", isize::MIN);
        for (index, expected) in [
            ("-1", -1),
            ("-2", -2),
            ("0", 0),
            ("8", 8),
            (&minimum, isize::MIN),
        ] {
            let source = format!(
                "import {{ laztty }} from 'laztty'; laztty.keymap.set('F8', laztty.action.ActivateTab({index}));"
            );
            let cfg = evaluate_profile(&source, false).unwrap();
            assert!(matches!(cfg.keys[0].action, Action::ActivateTab(value) if value == expected));
        }
        for invalid in ["1.5", "'1'", "NaN", "Infinity"] {
            let source = format!(
                "import {{ laztty }} from 'laztty'; laztty.keymap.set('F8', laztty.action.ActivateTab({invalid}));"
            );
            let error = evaluate_profile(&source, false).err().unwrap();
            assert!(format!("{error:#}").contains("integer or bigint tab index"));
        }
    }

    #[test]
    fn bundled_profile_preserves_personal_leader_and_resize_actions() {
        let (cfg, _) = evaluate(
            Path::new("examples/laztty.ts"),
            include_str!("../../../examples/laztty.ts"),
            false,
        )
        .unwrap();
        assert_eq!(cfg.font.as_deref(), Some("UDEV Gothic 35NFLG"));
        assert_eq!(cfg.font_size, Some(11.));
        assert_eq!(
            cfg.colors.palette().unwrap().split,
            Some(Rgb {
                r: 0x7b,
                g: 0x84,
                b: 0x96
            })
        );
        let keys = KeyMap::new_with_tables(cfg.keys, cfg.leader, cfg.key_tables).unwrap();
        let plain = KeyModifiers::default();
        let ctrl = KeyModifiers {
            ctrl: true,
            ..plain
        };
        let shifted_ctrl = KeyModifiers {
            shift: true,
            ..ctrl
        };
        assert_eq!(
            keys.leader_timeout(u16::from(b'Q'), ctrl),
            Some(std::time::Duration::from_millis(1000))
        );
        assert!(matches!(
            keys.lookup(u16::from(b'T'), shifted_ctrl),
            Some(Action::SpawnTab)
        ));
        for (key, direction) in [
            (b'H', Direction::Left),
            (b'J', Direction::Down),
            (b'K', Direction::Up),
            (b'L', Direction::Right),
        ] {
            assert!(
                matches!(keys.with_leader(u16::from(key), plain), Some(Action::SplitPane(found)) if *found == direction)
            );
            assert!(
                matches!(keys.lookup(u16::from(key), KeyModifiers { alt: true, ..plain }), Some(Action::ActivatePaneDirection(found)) if *found == direction)
            );
            assert!(
                matches!(keys.table_lookup("resize_mode", u16::from(key), plain), Some(Action::AdjustPaneSize(found, 1)) if *found == direction)
            );
        }
        assert!(
            matches!(keys.with_leader(u16::from(b'S'), plain), Some(Action::ActivateKeyTable(setting)) if setting.name == "resize_mode" && !setting.one_shot)
        );
        for key in [VK_ESCAPE, VK_RETURN] {
            assert!(matches!(
                keys.table_lookup("resize_mode", key, plain),
                Some(Action::PopKeyTable)
            ));
        }
    }

    #[test]
    fn tab_commands_and_key_table_defaults_deserialize_and_validate() {
        let source = r#"import { laztty } from 'laztty';
          const { keymap, action } = laztty;
          keymap.set('t', action.SpawnCommandInNewTab({ args: ['nu'], cwd: 'C:/work' }));
          keymap.set('n', action.ActivateTabRelative(-1));
          keymap.set('2', action.ActivateTab(1));
          keymap.set('w', action.CloseCurrentTab({ confirm: false }));
          keymap.set('s', action.ActivateKeyTable({ name: 'once' }));
          keymap.set('<Esc>', action.PopKeyTable(), { table: 'once' });
        "#;
        let cfg = evaluate_profile(source, false).unwrap();
        let keys = KeyMap::new_with_tables(cfg.keys, cfg.leader, cfg.key_tables).unwrap();
        let plain = KeyModifiers::default();
        assert!(
            matches!(keys.lookup(u16::from(b'T'), plain), Some(Action::SpawnCommandInNewTab(command)) if command.args == ["nu"] && command.cwd.as_deref() == Some(Path::new("C:/work")))
        );
        assert!(matches!(
            keys.lookup(u16::from(b'N'), plain),
            Some(Action::ActivateTabRelative(-1))
        ));
        assert!(matches!(
            keys.lookup(u16::from(b'2'), plain),
            Some(Action::ActivateTab(1))
        ));
        assert!(matches!(
            keys.lookup(u16::from(b'W'), plain),
            Some(Action::CloseCurrentTab(false))
        ));
        assert!(
            matches!(keys.lookup(u16::from(b'S'), plain), Some(Action::ActivateKeyTable(setting)) if setting.one_shot)
        );
        let unknown = evaluate_profile(
            "import { laztty } from 'laztty'; laztty.keymap.set('s', laztty.action.ActivateKeyTable({ name: 'missing' }));",
            false,
        ).unwrap();
        assert!(KeyMap::new_with_tables(unknown.keys, unknown.leader, unknown.key_tables).is_err());
        assert!(evaluate_profile(
            "import { laztty } from 'laztty'; laztty.keymap.set('t', laztty.action.SpawnCommandInNewTab({ args: [] }), { table: 'launch' });",
            false,
        ).is_err());
    }

    #[test]
    fn runs_startup_and_reload_hooks_and_applies_actions() {
        let source = r##"
import { laztty } from 'laztty';
laztty.on('config-loaded', (opt) => { opt.font_size = 14; });
laztty.on('gui-startup', (opt) => { opt.font_size = opt.font_size! + 1; });
laztty.opt.colors = { background: '#123456' };
laztty.keymap.set('F8', laztty.action.SendString('hello'));
"##;
        let cfg = evaluate_profile(source, true).unwrap();
        assert_eq!(cfg.font_size, Some(15.));
        assert_eq!(
            cfg.colors.palette().unwrap().background,
            Some(Rgb {
                r: 0x12,
                g: 0x34,
                b: 0x56
            })
        );
        assert!(
            matches!(KeyMap::new(cfg.keys, cfg.leader).unwrap().lookup(VK_F8,KeyModifiers::default()),Some(Action::SendString(text)) if text=="hello")
        );
        assert_eq!(
            evaluate_profile(source, false).unwrap().font_size,
            Some(14.)
        );
    }

    #[test]
    fn executes_typescript_modules_with_current_contents() {
        let directory = tempfile::tempdir().unwrap();
        let profile = directory.path().join("laztty.ts");
        let helpers = directory.path().join("helpers");
        std::fs::create_dir(&helpers).unwrap();
        std::fs::write(
            helpers.join("font.ts"),
            "export { Size } from '../size.ts';",
        )
        .unwrap();
        let size = directory.path().join("size.ts");
        let source = "import { laztty } from 'laztty'; import { Size } from './helpers/font.ts'; laztty.opt.font_size = Size.Body;";
        for value in [14, 16] {
            std::fs::write(&size, format!("export enum Size {{ Body = {value} }}")).unwrap();
            let (config, modules) = evaluate(&profile, source, value == 14).unwrap();
            assert_eq!(config.font_size, Some(value as f32));
            assert_eq!(modules.len(), 2);
            assert!(modules.iter().any(|module| module.path == size));
        }
    }

    #[test]
    fn reports_typescript_errors_and_bounds_execution() {
        let syntax = evaluate_profile("const broken: number = ;", false)
            .err()
            .unwrap();
        assert!(syntax.to_string().contains("test.ts:1:"));
        let loop_error = evaluate_profile("while (true) {}", false).err().unwrap();
        assert!(loop_error.to_string().contains("timed out"));
        assert!(
            evaluate_profile(
                "import { finishConfig } from 'laztty'; finishConfig(false);",
                false
            )
            .is_err()
        );
        assert!(evaluate_profile("import 'node:fs';", false).is_err());
    }

    #[test]
    fn rejects_malformed_settings_and_unsupported_actions() {
        for source in [
            "return { typo=true }",
            "return {font_size=-1}",
            "return 7",
            "return { default_prog={} }",
            "return { color_output='force' }",
            "return {keys={{key='F1',action={kind='BadAction'}}}}",
            "local l=require 'laztty'; l.on('typo',function() end); return {}",
        ] {
            assert!(
                evaluate(Path::new("test.lua"), source, true).is_err(),
                "{source}"
            );
        }
    }
}
