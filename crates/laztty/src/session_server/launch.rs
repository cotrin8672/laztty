use super::{
    Wake,
    clipboard::{Clipboard, Source},
};
use crate::{
    session_frame::MAX_FRAME_CELLS,
    session_wire::{Launch, LaunchStyle},
};
use anyhow::{Context, Result, ensure};
use laztty_core::{ColorOutput, TerminalEvent, TerminalHooks, TerminalSession};
use laztty_session::{PaneProgram, SshHost};
use laztty_surface::{ORZMA_SOCK_ENV, ORZMA_TOKEN_ENV, PIPE_ENV, TOKEN_ENV};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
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
    env: Vec<(String, String)>,
    color: ColorOutput,
    style: Option<LaunchStyle>,
    pub default_command: Vec<String>,
}

impl SpawnContext {
    pub fn new(
        wake: Wake,
        launch: Launch,
        clipboard: Clipboard,
    ) -> Result<(Self, Vec<String>, PathBuf, Geometry)> {
        let geometry = Geometry::new(launch.grid, launch.cell_px)?;
        let env = environment(launch.env)?;
        Ok((
            Self {
                wake,
                clipboard,
                env,
                color: launch.color,
                style: launch.style,
                default_command: launch.default_command,
            },
            launch.argv,
            PathBuf::from(launch.cwd),
            geometry,
        ))
    }

    pub fn start(
        &self,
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
        let source = self.clipboard.source();
        let clipboard = source.clone();
        let terminal = TerminalSession::spawn_from_launcher(
            argv,
            geometry.grid,
            geometry.cell_px,
            self.color,
            cwd,
            &self.env,
            TerminalHooks {
                notify: move |event| match event {
                    TerminalEvent::Output => wake.ready(),
                    TerminalEvent::ClipboardWrite(text) => clipboard.write(text),
                },
                clipboard: None,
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
    for key in [PIPE_ENV, TOKEN_ENV, ORZMA_SOCK_ENV, ORZMA_TOKEN_ENV] {
        result.remove(&key.to_ascii_uppercase());
    }
    Ok(result.into_values().collect())
}
