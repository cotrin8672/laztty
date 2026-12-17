use super::inherited_named_pane_env;
use crate::config::{Action, LaunchTarget};
use anyhow::{Context, Result, ensure};
use laztty_surface::PANE_IPC_ENV;
use laztty_terminal_api::Modifiers;
#[cfg(test)]
mod tests;

fn launch_target(action: &Action) -> Option<LaunchTarget<'_>> {
    match action {
        Action::SpawnCommandInNewTab(command) | Action::SpawnCommandInNewWindow(command) => {
            Some(LaunchTarget::Command(command))
        }
        Action::SpawnSshInNewTab(entry) | Action::SpawnSshInNewWindow(entry) => {
            Some(LaunchTarget::Ssh(&entry.host))
        }
        _ => None,
    }
}

pub(crate) fn spawn_window(
    options: &crate::options::Options,
    base: std::path::PathBuf,
    action: &Action,
) -> Result<()> {
    let entry = launch_target(action);
    let cwd = match entry {
        Some(LaunchTarget::Command(item)) => item
            .cwd
            .as_ref()
            .map_or_else(|| base.clone(), |path| base.join(path)),
        _ => base,
    };
    ensure!(cwd.is_dir(), "Directory not found: {}", cwd.display());
    let mut child = std::process::Command::new(crate::session_pipe::role_path(
        crate::session_pipe::Role::Client,
    )?);
    child.args(&options.window_args).arg("--cwd").arg(cwd);
    for key in PANE_IPC_ENV
        .into_iter()
        .chain([laztty_terminal_api::RESUME_TOKEN_ENV])
        .chain(inherited_named_pane_env().iter().copied())
    {
        child.env_remove(key);
    }
    match entry {
        Some(LaunchTarget::Command(item)) => {
            child.arg("--").args(&item.args);
        }
        Some(LaunchTarget::Ssh(host)) => {
            child.arg("--ssh").arg(host.as_str());
        }
        None => {}
    }
    child.spawn().context("start new terminal window")?;
    Ok(())
}

pub(crate) fn is_window_drag_chord(mods: Modifiers, win: bool) -> bool {
    !mods.alt && ((mods.ctrl && mods.shift && !win) || (!mods.ctrl && !mods.shift && win))
}
