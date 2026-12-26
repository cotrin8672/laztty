use super::{
    NAMED_PANE_ENV, Wake,
    clipboard::{Clipboard, Source},
    dnd::DndOutbox,
    resume::Hook,
    session::ShellImage,
    surface::Surfaces,
};
use crate::{
    session_frame::MAX_FRAME_CELLS,
    session_wire::{Launch, LaunchStyle, PaneEvent, SHELL_EVENT_QUEUE_CAPACITY, ShellEventFilter},
};
use anyhow::{Context, Result, ensure};
use laztty_core::{
    ColorOutput, KittyGraphicsOptions, TerminalEvent, TerminalHooks, TerminalSession,
};
use laztty_core::{read_or_recover, write_or_recover};
use laztty_session::{PaneId, PaneProgram, SshHost};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{Arc, RwLock, mpsc},
};

impl LaunchStyle {
    pub(crate) fn apply(&self, terminal: &TerminalSession) {
        self.apply_palette(terminal);
        self.apply_cursor(terminal);
    }

    pub(crate) fn apply_palette(&self, terminal: &TerminalSession) {
        terminal.set_default_colors(self.foreground, self.background);
        terminal.set_ansi_palette(self.ansi, self.generate_extended);
    }

    pub(crate) fn apply_cursor(&self, terminal: &TerminalSession) {
        terminal.set_default_cursor(self.cursor, self.cursor_blinking);
        terminal.set_cursor_colors(
            self.cursor_foreground,
            self.cursor_background,
            self.cursor_border,
        );
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Geometry {
    pub grid: (u16, u16),
    pub cell_px: (u32, u32),
}

impl Geometry {
    pub fn new(grid: (u16, u16), cell_px: (u32, u32)) -> Result<Self> {
        ensure!(
            grid.0 >= 2
                && grid.1 > 0
                && grid.0 <= i16::MAX as u16
                && grid.1 <= i16::MAX as u16
                && usize::from(grid.0) * usize::from(grid.1) <= MAX_FRAME_CELLS,
            "invalid session grid"
        );
        ensure!(
            cell_px.0 > 0
                && cell_px.1 > 0
                && cell_px.0.checked_mul(u32::from(grid.0)).is_some()
                && cell_px.1.checked_mul(u32::from(grid.1)).is_some(),
            "invalid session cell size"
        );
        Ok(Self { grid, cell_px })
    }

    pub fn pane(self, grid: (u16, u16)) -> Self {
        Self { grid, ..self }
    }
}

pub(super) struct SpawnContext {
    launcher: Arc<Launcher>,
    /// `resume: "auto"`: resume verified candidates without a review.
    pub auto: bool,
    pub default_command: Vec<String>,
    pub directory: PathBuf,
    pub shell_events: mpsc::Receiver<PaneEvent>,
    pub surfaces: Surfaces,
}

// Only the session drains shell events. Workers share the sending side,
// including changes to the watch filter made while a shell is starting.
struct Launcher {
    #[cfg(test)]
    panic_next_shell: std::sync::atomic::AtomicBool,
    wake: Wake,
    resume: Arc<super::resume::Policy>,
    clipboard: Clipboard,
    dnd: DndOutbox,
    env: Vec<(String, String)>,
    defaults: RwLock<Defaults>,
    shell_event_filter: Arc<RwLock<ShellEventFilter>>,
    shell_event_input: mpsc::SyncSender<PaneEvent>,
}

struct PaneDefaults {
    env: Vec<(String, String)>,
    color: ColorOutput,
    kitty_graphics: KittyGraphicsOptions,
    terminal_settings: laztty_terminal_api::TerminalSettings,
}

pub(super) struct HostDefaults {
    pub(super) command: Vec<String>,
    pub(super) graphics: KittyGraphicsOptions,
    pub(super) terminal: laztty_terminal_api::TerminalSettings,
    pub(super) env: BTreeMap<String, String>,
}

struct Defaults {
    color: ColorOutput,
    kitty_graphics: KittyGraphicsOptions,
    terminal_settings: laztty_terminal_api::TerminalSettings,
    shell_env: BTreeMap<String, String>,
    style: Option<LaunchStyle>,
}

pub(super) type StartedShell = (TerminalSession, PaneProgram, Source, PathBuf);

pub(super) struct PreparedShell {
    launcher: Arc<Launcher>,
    pane: PaneId,
    command: Vec<String>,
    cwd: PathBuf,
    fallback: PathBuf,
    geometry: Geometry,
}

impl SpawnContext {
    pub fn new(
        wake: Wake,
        id: &str,
        launch: Launch,
        clipboard: Clipboard,
        dnd: DndOutbox,
        resume: Arc<super::resume::Policy>,
        scope: crate::session_pipe::Scope,
    ) -> Result<(Self, Vec<String>, Geometry)> {
        let geometry = Geometry::new(launch.grid, launch.cell_px)?;
        launch.terminal_settings.validate()?;
        crate::session_wire::validate_shell_env(&launch.shell_env)?;
        let mut env = environment(launch.env)?;
        env.push(("LAZTTY_SESSION".into(), wake.key().name.to_string()));
        env.push(("LAZTTY_SESSION_ID".into(), id.into()));
        env.push((
            "LAZTTY_SESSION_SCOPE".into(),
            scope.environment_name().into(),
        ));
        if let Some(executable) =
            crate::session_pipe::role_path(crate::session_pipe::Role::Client)?.to_str()
        {
            env.push(("LAZTTY_EXE".into(), executable.into()));
        }
        let (shell_event_input, shell_events) = mpsc::sync_channel(SHELL_EVENT_QUEUE_CAPACITY);
        Ok((
            Self {
                auto: launch.program_resume && launch.resume_auto,
                launcher: Arc::new(Launcher {
                    #[cfg(test)]
                    panic_next_shell: Default::default(),
                    wake,
                    resume,
                    clipboard,
                    dnd,
                    env,
                    defaults: RwLock::new(Defaults {
                        color: launch.color,
                        kitty_graphics: launch.kitty_graphics,
                        terminal_settings: launch.terminal_settings,
                        shell_env: launch.shell_env,
                        style: launch.style,
                    }),
                    shell_event_filter: Arc::default(),
                    shell_event_input,
                }),
                default_command: launch.default_command,
                directory: PathBuf::from(launch.cwd),
                shell_events,
                surfaces: Surfaces::default(),
            },
            launch.argv,
            geometry,
        ))
    }

    pub(super) fn path(&self) -> Option<String> {
        self.launcher.path()
    }

    pub(super) fn resume_policy(&self) -> &super::resume::Policy {
        &self.launcher.resume
    }

    pub(super) fn reload(
        &mut self,
        display: Option<(LaunchStyle, ColorOutput)>,
        host: Option<HostDefaults>,
    ) {
        if display.is_none() && host.is_none() {
            return;
        }
        // A pending spawn reads one coherent set of defaults.
        let mut defaults = write_or_recover(&self.launcher.defaults);
        if let Some((style, color)) = display {
            defaults.color = color;
            defaults.style = Some(style);
        }
        if let Some(host) = host {
            self.default_command = host.command;
            defaults.kitty_graphics = host.graphics;
            defaults.terminal_settings = host.terminal;
            defaults.shell_env = host.env;
        }
    }

    #[cfg(test)]
    pub(super) fn panic_next_shell(&self) {
        self.launcher
            .panic_next_shell
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }

    pub fn watch_shell_events(&self, filter: ShellEventFilter) {
        *write_or_recover(&self.launcher.shell_event_filter) = filter;
    }

    /// Replay a wake that may have been drained before a worker's terminal
    /// was installed in the mux (including an immediate process exit).
    pub(super) fn notify_ready(&self) {
        self.launcher.wake.ready();
    }

    /// Capture only the current default shell. Directory access and process
    /// creation are deferred until the worker is outside the session lock.
    pub(super) fn prepare_shell(
        &self,
        pane: PaneId,
        cwd: PathBuf,
        geometry: Geometry,
    ) -> PreparedShell {
        PreparedShell {
            launcher: Arc::clone(&self.launcher),
            pane,
            command: self.default_command.clone(),
            cwd,
            fallback: self.directory.clone(),
            geometry,
        }
    }

    pub fn start(
        &self,
        pane: PaneId,
        argv: Vec<String>,
        ssh_host: Option<SshHost>,
        cwd: &Path,
        geometry: Geometry,
    ) -> Result<(TerminalSession, PaneProgram, Source)> {
        check_directory(cwd)?;
        let origin = if argv == self.default_command {
            Origin::Shell
        } else {
            Origin::Command
        };
        self.launcher
            .start(pane, argv, ssh_host, cwd, geometry, origin)
    }
}

impl PreparedShell {
    pub(super) fn command(&self) -> &[String] {
        &self.command
    }

    pub(super) fn start_hook(
        &self,
        command: Vec<String>,
        cwd: &Path,
        hook: Hook,
    ) -> Result<StartedShell> {
        let (terminal, program, source) = self.launcher.start(
            self.pane,
            command,
            None,
            cwd,
            self.geometry,
            Origin::Hook(&self.command, hook),
        )?;
        Ok((terminal, program, source, cwd.to_owned()))
    }

    pub(super) fn start_program(
        &self,
        argv: Vec<String>,
        image: &Path,
        cwd: &Path,
    ) -> Result<StartedShell> {
        #[cfg(test)]
        self.check_launch();
        let (terminal, program, source) = self
            .launcher
            .start(
                self.pane,
                argv,
                None,
                cwd,
                self.geometry,
                Origin::Program(image),
            )
            .map_err(|_| anyhow::anyhow!("saved program could not be started"))?;
        Ok((terminal, program, source, cwd.to_owned()))
    }

    #[cfg(test)]
    fn check_launch(&self) {
        if self
            .launcher
            .panic_next_shell
            .swap(false, std::sync::atomic::Ordering::SeqCst)
        {
            panic!("injected recovery launch failure");
        }
    }

    pub(super) fn start(self) -> Result<StartedShell> {
        #[cfg(test)]
        self.check_launch();
        let cwd = shell_directory(self.cwd, self.fallback)?;
        let (terminal, program, source) = self.launcher.start(
            self.pane,
            self.command,
            None,
            &cwd,
            self.geometry,
            Origin::Shell,
        )?;
        Ok((terminal, program, source, cwd))
    }
}

fn shell_directory(saved: PathBuf, fallback: PathBuf) -> Result<PathBuf> {
    if saved.is_absolute() && saved.is_dir() {
        return Ok(saved);
    }
    check_directory(&fallback)?;
    Ok(fallback)
}

fn check_directory(cwd: &Path) -> Result<()> {
    ensure!(
        cwd.is_absolute() && cwd.is_dir(),
        "directory not found: {}",
        cwd.display()
    );
    Ok(())
}

enum Origin<'a> {
    Shell,
    Hook(&'a [String], Hook),
    Command,
    Program(&'a Path),
}

impl Launcher {
    fn path(&self) -> Option<String> {
        let defaults = read_or_recover(&self.defaults);
        defaults
            .shell_env
            .iter()
            .find_map(|(name, value)| name.eq_ignore_ascii_case("PATH").then_some(value))
            .or_else(|| {
                self.env
                    .iter()
                    .find_map(|(name, value)| name.eq_ignore_ascii_case("PATH").then_some(value))
            })
            .cloned()
    }

    fn pane_defaults(&self, local: bool) -> PaneDefaults {
        let defaults = read_or_recover(&self.defaults);
        let mut env = self.env.clone();
        if local {
            apply_env(&mut env, &defaults.shell_env);
        }
        PaneDefaults {
            env,
            color: defaults.color,
            kitty_graphics: defaults.kitty_graphics,
            terminal_settings: defaults.terminal_settings.clone(),
        }
    }

    fn start(
        &self,
        pane: PaneId,
        argv: Vec<String>,
        ssh_host: Option<SshHost>,
        cwd: &Path,
        geometry: Geometry,
        origin: Origin<'_>,
    ) -> Result<(TerminalSession, PaneProgram, Source)> {
        let argv = ssh_host.as_ref().map_or(argv, SshHost::command);
        let program = argv.first().context("missing shell executable")?.clone();
        ensure!(!program.is_empty(), "missing shell executable");
        ensure!(
            argv.iter().all(|arg| !arg.contains('\0')),
            "invalid command argument"
        );
        let PaneDefaults {
            mut env,
            color,
            kitty_graphics,
            terminal_settings,
        } = self.pane_defaults(ssh_host.is_none());
        let path = env
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case("PATH"))
            .map(|(_, value)| value.as_str());
        let pending = self.resume.prepare(ssh_host.is_none(), self.wake.clone());
        let shell = pending.as_ref().and_then(|_| match &origin {
            Origin::Shell => ShellImage::configured(&argv, path),
            Origin::Hook(command, _) => ShellImage::configured(command, path),
            Origin::Program(_) | Origin::Command => None,
        });
        let resume = pending.as_ref().map(|item| item.inbox.clone());
        let wake = self.wake.clone();
        let shell_events = self.shell_event_input.clone();
        let shell_event_filter = self.shell_event_filter.clone();
        env.push(("LAZTTY_PANE_ID".into(), pane.to_string()));
        let source = self.clipboard.source();
        let clipboard = source.clone();
        let backend = clipboard.backend();
        let dnd = self.dnd.clone();
        let terminal = TerminalSession::spawn_from_launcher(
            argv,
            geometry.grid,
            geometry.cell_px,
            color,
            cwd,
            laztty_core::LauncherEnvironment {
                entries: &env,
                resume_image: match origin {
                    Origin::Program(image) => Some(image),
                    _ => None,
                },
                resume_token: pending.as_ref().map(|item| item.inbox.token.as_str()),
            },
            TerminalHooks {
                notify: move |event| match event {
                    TerminalEvent::Output => wake.ready(),
                    TerminalEvent::ProgramResume(body) => {
                        if let Some(inbox) = &resume {
                            inbox.receive(body);
                        }
                    }
                    TerminalEvent::ClipboardWrite(text) => {
                        clipboard.write(text);
                        wake.ready();
                    }
                    TerminalEvent::ClipboardRead(request) => {
                        clipboard.read(request);
                        wake.ready();
                    }
                    TerminalEvent::Shell(event) => {
                        if read_or_recover(&shell_event_filter).accepts(&event)
                            && shell_events
                                .try_send(PaneEvent {
                                    pane_id: pane,
                                    event,
                                })
                                .is_ok()
                        {
                            wake.ready();
                        }
                    }
                    // The owning window collects these with its next poll.
                    TerminalEvent::KittyDnd { owner, event } => {
                        dnd.push(owner, pane, event);
                        wake.ready();
                    }
                },
                clipboard: backend,
                kitty_graphics: kitty_graphics.for_local_pty(ssh_host.is_none()),
                terminal_settings,
                frame_mode: laztty_core::FrameMode::OnDemand,
                offline_orzma_apc: true,
            },
        )
        .context("launch terminal process")?;
        if let Some(pending) = pending {
            let hook = match origin {
                Origin::Hook(_, hook) => Some(hook),
                _ => None,
            };
            self.resume.bind(pane, pending, &terminal, shell, hook);
        }
        if let Some(style) = &read_or_recover(&self.defaults).style {
            style.apply(&terminal);
        }
        let program = ssh_host.map_or(PaneProgram::Local(program), PaneProgram::Ssh);
        Ok((terminal, program, source))
    }
}

fn apply_env(env: &mut Vec<(String, String)>, overrides: &BTreeMap<String, String>) {
    for (name, value) in overrides {
        env.retain(|(old, _)| !old.eq_ignore_ascii_case(name));
        env.push((name.clone(), value.clone()));
    }
}

fn environment(caller: Vec<(String, String)>) -> Result<Vec<(String, String)>> {
    let mut result = BTreeMap::new();
    for (key, value) in caller {
        ensure!(
            !key.is_empty() && !key.contains(['=', '\0']) && !value.contains('\0'),
            "invalid launch environment entry"
        );
        result.insert(key.to_ascii_uppercase(), (key, value));
    }
    for key in NAMED_PANE_ENV
        .into_iter()
        .chain([laztty_core::RESUME_TOKEN_ENV])
    {
        result.remove(&key.to_ascii_uppercase());
    }
    Ok(result.into_values().collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recovered_shell_prefers_saved_directory_and_requires_a_usable_fallback() {
        let root = tempfile::tempdir().unwrap();
        let fallback = root.path().to_owned();
        let saved = fallback.join("saved");
        let missing = fallback.join("missing");
        std::fs::create_dir(&saved).unwrap();
        assert_eq!(
            shell_directory(saved.clone(), missing.clone()).unwrap(),
            saved
        );
        assert_eq!(
            shell_directory(missing.clone(), fallback.clone()).unwrap(),
            fallback
        );
        assert!(shell_directory(missing, PathBuf::from(".")).is_err());
    }

    #[test]
    fn configured_environment_replaces_only_named_variables() {
        let mut env = vec![
            ("Path".into(), "old".into()),
            ("OTHER".into(), "keep".into()),
        ];
        let overrides =
            BTreeMap::from([("PATH".into(), "new".into()), ("EMPTY".into(), "".into())]);
        crate::session_wire::validate_shell_env(&overrides).unwrap();
        apply_env(&mut env, &overrides);
        assert_eq!(
            env,
            vec![
                ("OTHER".into(), "keep".into()),
                ("EMPTY".into(), "".into()),
                ("PATH".into(), "new".into())
            ]
        );
        for name in crate::session_wire::NAMED_PANE_ENV.into_iter().chain([
            "TERM",
            "NO_COLOR",
            "COLORTERM",
            laztty_terminal_api::RESUME_TOKEN_ENV,
        ]) {
            let invalid = BTreeMap::from([(name.to_ascii_lowercase(), "invalid".into())]);
            assert!(
                crate::session_wire::validate_shell_env(&invalid).is_err(),
                "{name}"
            );
        }
    }

    #[test]
    fn named_launch_drops_inherited_pane_variables_case_insensitively() {
        let inherited = [
            "laztty_exe",
            "laztty_session",
            "laztty_session_id",
            "laztty_pane_id",
            "laztty_session_scope",
            "oSc7577_ToKeN",
        ]
        .into_iter()
        .map(|key| (key.to_owned(), "old pane".to_owned()))
        .chain([("Path".into(), "old".into()), ("PATH".into(), "new".into())])
        .collect();

        assert_eq!(
            environment(inherited).unwrap(),
            [("PATH".to_owned(), "new".to_owned())]
        );
        assert_eq!(
            environment(vec![("invalid".into(), "bad\0value".into())])
                .unwrap_err()
                .to_string(),
            "invalid launch environment entry"
        );
    }
}
