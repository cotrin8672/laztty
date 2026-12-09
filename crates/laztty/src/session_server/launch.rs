use super::{
    Wake,
    clipboard::{Clipboard, Source},
    dnd::DndOutbox,
};
use crate::{
    session_frame::MAX_FRAME_CELLS,
    session_wire::{Launch, LaunchStyle, USER_VAR_QUEUE_CAPACITY, UserVarEvent},
};
use anyhow::{Context, Result, ensure};
use laztty_core::{
    ColorOutput, KittyGraphicsOptions, TerminalEvent, TerminalHooks, TerminalSession,
};
use laztty_session::{PaneId, PaneProgram, SshHost};
use laztty_surface::{ORZMA_SOCK_ENV, ORZMA_TOKEN_ENV, PIPE_ENV, TOKEN_ENV};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::{Arc, RwLock, mpsc},
};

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
    wake: Wake,
    clipboard: Clipboard,
    dnd: DndOutbox,
    env: Vec<(String, String)>,
    color: ColorOutput,
    kitty_graphics: KittyGraphicsOptions,
    style: Option<LaunchStyle>,
    pub default_command: Vec<String>,
    pub directory: PathBuf,
    user_var_names: Arc<RwLock<BTreeSet<String>>>,
    user_var_input: mpsc::SyncSender<UserVarEvent>,
    pub user_vars: mpsc::Receiver<UserVarEvent>,
}

impl SpawnContext {
    pub fn new(
        wake: Wake,
        id: &str,
        launch: Launch,
        clipboard: Clipboard,
        dnd: DndOutbox,
    ) -> Result<(Self, Vec<String>, Geometry)> {
        let geometry = Geometry::new(launch.grid, launch.cell_px)?;
        let mut env = environment(launch.env)?;
        env.push(("LAZTTY_SESSION".into(), wake.key().name.to_string()));
        env.push(("LAZTTY_SESSION_ID".into(), id.into()));
        if let Some(executable) = std::env::current_exe()?.to_str() {
            env.push(("LAZTTY_EXE".into(), executable.into()));
        }
        let (user_var_input, user_vars) = mpsc::sync_channel(USER_VAR_QUEUE_CAPACITY);
        Ok((
            Self {
                wake,
                clipboard,
                dnd,
                env,
                color: launch.color,
                kitty_graphics: launch.kitty_graphics,
                style: launch.style,
                default_command: launch.default_command,
                directory: PathBuf::from(launch.cwd),
                user_var_names: Arc::default(),
                user_var_input,
                user_vars,
            },
            launch.argv,
            geometry,
        ))
    }

    pub fn watch_user_vars(&self, names: BTreeSet<String>) {
        *self.user_var_names.write().unwrap() = names;
    }

    pub fn start(
        &self,
        pane: PaneId,
        argv: Vec<String>,
        ssh_host: Option<SshHost>,
        cwd: &Path,
        geometry: Geometry,
    ) -> Result<(TerminalSession, PaneProgram, Source)> {
        ensure!(
            cwd.is_absolute() && cwd.is_dir(),
            "directory not found: {}",
            cwd.display()
        );
        let argv = ssh_host.as_ref().map_or(argv, SshHost::command);
        let program = argv.first().context("missing shell executable")?.clone();
        ensure!(!program.is_empty(), "missing shell executable");
        ensure!(
            argv.iter().all(|arg| !arg.contains('\0')),
            "invalid command argument"
        );
        let wake = self.wake.clone();
        let user_vars = self.user_var_input.clone();
        let user_var_names = self.user_var_names.clone();
        let mut env = self.env.clone();
        env.push(("LAZTTY_PANE_ID".into(), pane.to_string()));
        let source = self.clipboard.source();
        let clipboard = source.clone();
        let dnd = self.dnd.clone();
        let terminal = TerminalSession::spawn_from_launcher(
            argv,
            geometry.grid,
            geometry.cell_px,
            self.color,
            cwd,
            &env,
            TerminalHooks {
                notify: move |event| match event {
                    TerminalEvent::Output => wake.ready(),
                    TerminalEvent::ClipboardWrite(text) => clipboard.write(text),
                    TerminalEvent::ClipboardRead(request) => {
                        clipboard.read(request);
                        wake.ready();
                    }
                    TerminalEvent::UserVarSet { name, value }
                        if user_var_names.read().unwrap().contains(&name) =>
                    {
                        if user_vars
                            .try_send(UserVarEvent {
                                pane_id: pane,
                                name,
                                value,
                            })
                            .is_ok()
                        {
                            wake.ready();
                        }
                    }
                    // The owning window collects these with its next poll.
                    TerminalEvent::KittyDnd { owner, event } => dnd.push(owner, pane, event),
                    _ => {}
                },
                clipboard: None,
                kitty_graphics: self.kitty_graphics.for_local_pty(ssh_host.is_none()),
            },
        )
        .context("launch terminal process")?;
        if let Some(style) = &self.style {
            terminal.set_default_colors(style.foreground, style.background);
            terminal.set_ansi_palette(style.ansi);
            terminal.set_default_cursor(style.cursor, style.cursor_blinking);
            terminal.set_cursor_colors(
                style.cursor_foreground,
                style.cursor_background,
                style.cursor_border,
            );
        }
        let program = ssh_host.map_or(PaneProgram::Local(program), PaneProgram::Ssh);
        Ok((terminal, program, source))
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
    // Inherited Surface credentials belong to the originating pane.
    for key in [
        PIPE_ENV,
        TOKEN_ENV,
        ORZMA_SOCK_ENV,
        ORZMA_TOKEN_ENV,
        "LAZTTY_EXE",
        "LAZTTY_SESSION",
        "LAZTTY_SESSION_ID",
        "LAZTTY_PANE_ID",
    ] {
        result.remove(&key.to_ascii_uppercase());
    }
    Ok(result.into_values().collect())
}
