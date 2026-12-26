use crate::{
    ColorOutput, KittyGraphicsOptions, Screen, Size, TerminalEvent, TerminalHooks, TerminalSession,
    worker,
};
#[cfg(windows)]
use crate::{bundled_conpty_loaded, interrupt, launcher};
use anyhow::{Context, Result, ensure};
use portable_pty::{CommandBuilder, native_pty_system};
use std::io::{ErrorKind, Read, Write};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;

enum ChildEnvironment<'a> {
    Overrides(&'a [(&'a str, Option<&'a str>)]),
    Launcher(crate::LauncherEnvironment<'a>),
}

impl ChildEnvironment<'_> {
    fn resume_image(&self) -> Option<&std::path::Path> {
        match self {
            Self::Launcher(env) => env.resume_image,
            Self::Overrides(_) => None,
        }
    }

    fn command(&self, program: &str, cwd: &std::path::Path) -> Result<CommandBuilder> {
        #[cfg(windows)]
        if let Some(image) = self.resume_image() {
            ensure!(
                cwd.is_absolute() && cwd.is_dir(),
                "unavailable resume directory"
            );
            return CommandBuilder::new_with_application(image, program);
        } else if let Self::Launcher(env) = self {
            return Ok(CommandBuilder::new(launcher::image(
                program,
                cwd,
                env.entries,
            )?));
        }
        #[cfg(not(windows))]
        {
            let _ = cwd;
            ensure!(self.resume_image().is_none(), "resume requires Windows");
        }
        Ok(CommandBuilder::new(program))
    }

    fn apply(self, command: &mut CommandBuilder, color_output: ColorOutput) -> Result<()> {
        match self {
            Self::Launcher(environment) => {
                command.env_clear();
                for (key, value) in environment.entries {
                    ensure!(
                        !key.is_empty() && !key.contains(['=', '\0']) && !value.contains('\0'),
                        "invalid launcher environment entry"
                    );
                    command.env(key, value);
                }
            }
            Self::Overrides(_) => {
                // portable-pty rebuilds Windows PATH from the registry. Preserve
                // the PATH supplied by the launcher, including virtual environments.
                #[cfg(windows)]
                match std::env::var_os("PATH") {
                    Some(path) => command.env("Path", path),
                    None => command.env_remove("Path"),
                }
            }
        }
        let dumb_launcher = command
            .get_env("TERM")
            .is_some_and(|term| term.eq_ignore_ascii_case("dumb"));
        match color_output {
            ColorOutput::Always => command.env_remove("NO_COLOR"),
            ColorOutput::Auto if dumb_launcher => command.env_remove("NO_COLOR"),
            ColorOutput::Never => command.env("NO_COLOR", "1"),
            ColorOutput::Auto => (),
        }
        command.env("TERM", "xterm-256color");
        command.env("COLORTERM", "truecolor");
        if let Self::Overrides(overrides) = self {
            for &(name, value) in overrides {
                match value {
                    Some(value) => command.env(name, value),
                    None => command.env_remove(name),
                }
            }
        }
        // Never inherit a parent pane's token, including via overrides.
        command.env_remove(crate::RESUME_TOKEN_ENV);
        if let Self::Launcher(launcher) = self
            && let Some(token) = launcher.resume_token
        {
            command.env(crate::RESUME_TOKEN_ENV, token);
        }
        Ok(())
    }
}

fn configure_offline_orzma(screen: &mut Screen, enabled: bool) -> Result<()> {
    if enabled {
        ensure!(
            screen.ghostty.enable_apc_v2(),
            "initialize offline Orzma APC"
        );
    }
    Ok(())
}

impl TerminalSession {
    pub fn spawn(
        argv: Vec<String>,
        cols: u16,
        rows: u16,
        wake: impl Fn() + Send + Sync + 'static,
    ) -> Result<Self> {
        Self::spawn_with_color(argv, cols, rows, ColorOutput::Auto, wake)
    }

    pub fn spawn_with_color(
        argv: Vec<String>,
        cols: u16,
        rows: u16,
        color_output: ColorOutput,
        wake: impl Fn() + Send + Sync + 'static,
    ) -> Result<Self> {
        Self::spawn_with_hooks(
            argv,
            (cols, rows),
            (0, 0),
            color_output,
            &std::env::current_dir()?,
            &[],
            TerminalHooks {
                notify: move |event| {
                    if let TerminalEvent::Output = event {
                        wake();
                    }
                },
                clipboard: None,
                kitty_graphics: KittyGraphicsOptions::default(),
                terminal_settings: Default::default(),
                frame_mode: crate::FrameMode::Cache,
                offline_orzma_apc: false,
            },
        )
    }

    pub fn spawn_with_hooks(
        argv: Vec<String>,
        grid: (u16, u16),
        cell_size: (u32, u32),
        color_output: ColorOutput,
        cwd: &std::path::Path,
        env: &[(&str, Option<&str>)],
        hooks: TerminalHooks<impl Fn(TerminalEvent) + Send + Sync + 'static>,
    ) -> Result<Self> {
        Self::spawn_child(
            argv,
            grid,
            cell_size,
            color_output,
            cwd,
            ChildEnvironment::Overrides(env),
            hooks,
        )
    }

    /// Create a PTY from the connecting launcher's full environment. A long-lived
    /// server may have started from a different console, PATH or virtual environment.
    ///
    /// Frame delivery is selected independently using the caller-provided hooks.
    pub fn spawn_from_launcher(
        argv: Vec<String>,
        grid: (u16, u16),
        cell_size: (u32, u32),
        color_output: ColorOutput,
        cwd: &std::path::Path,
        env: crate::LauncherEnvironment<'_>,
        hooks: TerminalHooks<impl Fn(TerminalEvent) + Send + Sync + 'static>,
    ) -> Result<Self> {
        Self::spawn_child(
            argv,
            grid,
            cell_size,
            color_output,
            cwd,
            ChildEnvironment::Launcher(env),
            hooks,
        )
    }

    fn spawn_child(
        argv: Vec<String>,
        grid: (u16, u16),
        cell_size: (u32, u32),
        color_output: ColorOutput,
        cwd: &std::path::Path,
        env: ChildEnvironment<'_>,
        hooks: TerminalHooks<impl Fn(TerminalEvent) + Send + Sync + 'static>,
    ) -> Result<Self> {
        let frame_mode = hooks.frame_mode;
        let (program, args) = argv.split_first().context("missing shell executable")?;
        let size = Size::new(grid.0, grid.1)?;
        let pair = native_pty_system()
            .openpty(size.pty())
            .context("open pseudoterminal")?;
        #[cfg(windows)]
        let text_sizing = bundled_conpty_loaded();
        let clipboard = hooks.clipboard.filter(|backend| backend.supports_kitty());
        let mut reader = pair.master.try_clone_reader()?;
        let mut output = pair.master.take_writer()?;
        let mut command = env.command(program, cwd)?;
        command.args(args);
        let resuming = env.resume_image().is_some();
        env.apply(&mut command, color_output)?;
        command.cwd(cwd);
        let (writer, writes) = mpsc::channel::<Vec<u8>>();
        // Keep PTY reads bounded even while input or a redraw takes priority.
        let (reads, input) = crossbeam_channel::bounded(2);
        let (worker, shared) = worker::start(
            move || {
                let mut screen = Screen::new(size)?;
                screen
                    .ghostty
                    .set_terminal_settings(&hooks.terminal_settings)?;
                configure_offline_orzma(&mut screen, hooks.offline_orzma_apc)?;
                #[cfg(windows)]
                screen.ghostty.set_text_sizing(text_sizing);
                if hooks.kitty_graphics != KittyGraphicsOptions::default() {
                    screen
                        .ghostty
                        .set_kitty_graphics_options(hooks.kitty_graphics)?;
                }
                screen.ghostty.set_cell_size(cell_size.0, cell_size.1);
                if screen.ghostty.native().cell_size_changed() {
                    screen.ghostty.resize(size)?;
                }
                if let Some(clipboard) = clipboard {
                    screen.ghostty.install_clipboard(clipboard)?;
                }
                Ok(screen)
            },
            Box::new(hooks.notify),
            input,
            writer.clone(),
            frame_mode,
        )?;
        let mut child = pair.slave.spawn_command(command).with_context(|| {
            if resuming {
                "launch approved application".to_owned()
            } else {
                format!("launch {program}")
            }
        })?;
        drop(pair.slave);
        let killer = Mutex::new(Some(child.clone_killer()));
        #[cfg(windows)]
        let interrupt = child
            .process_id()
            .map(interrupt::InterruptWatch::new)
            .transpose()?
            .map(Arc::new);
        let master = Arc::new(Mutex::new(Some(pair.master)));
        #[cfg(windows)]
        let input_watch = interrupt.clone();
        thread::spawn(move || {
            for bytes in writes {
                #[cfg(windows)]
                if bytes.contains(&3)
                    && let Some(watch) = &input_watch
                {
                    watch.prepare();
                }
                if output
                    .write_all(&bytes)
                    .and_then(|_| output.flush())
                    .is_err()
                {
                    break;
                }
            }
        });
        thread::spawn(move || {
            let mut buf = [0u8; 16384];
            loop {
                match reader.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        if reads.send(buf[..n].to_vec()).is_err() {
                            break;
                        }
                    }
                    Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                    Err(_) => break,
                }
            }
        });
        let child_master = master.clone();
        #[cfg(windows)]
        let exit_watch = interrupt.clone();
        thread::spawn(move || {
            let _status = child.wait();
            #[cfg(windows)]
            if let (Some(watch), Ok(status)) = (exit_watch, _status) {
                watch.wait_after_exit(status.exit_code());
            }
            // Closing ConPTY flushes its final output and unblocks the reader.
            let finished = worker::lock_or_recover(&child_master).take();
            drop(finished);
        });
        Ok(Self {
            #[cfg(windows)]
            interrupt,
            shared,
            worker: Arc::new(worker),
            master,
            writer,
            killer,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{LauncherEnvironment, RESUME_TOKEN_ENV};
    use std::ffi::OsStr;

    #[test]
    fn launcher_rejects_invalid_environment_entries() {
        for (key, value) in [("", "x"), ("a=b", "x"), ("a\0b", "x"), ("a", "x\0y")] {
            let mut command = CommandBuilder::new("shell");
            let result = ChildEnvironment::Launcher(LauncherEnvironment {
                entries: &[(key.into(), value.into())],
                resume_token: None,
                resume_image: None,
            })
            .apply(&mut command, ColorOutput::Auto);
            assert_eq!(
                result.unwrap_err().to_string(),
                "invalid launcher environment entry"
            );
        }
    }

    #[test]
    fn launcher_applies_color_policy_and_only_accepts_an_issued_token() {
        let entries = [
            ("NO_COLOR".into(), "caller".into()),
            (RESUME_TOKEN_ENV.into(), "untrusted".into()),
        ];
        for (color, expected, issued) in [
            (ColorOutput::Always, None, Some("issued")),
            (ColorOutput::Never, Some("1"), None),
            (ColorOutput::Auto, Some("caller"), None),
        ] {
            let mut command = CommandBuilder::new("shell");
            command.env("TERM", "dumb");
            ChildEnvironment::Launcher(LauncherEnvironment {
                entries: &entries,
                resume_token: issued,
                resume_image: None,
            })
            .apply(&mut command, color)
            .unwrap();
            assert_eq!(command.get_env("NO_COLOR"), expected.map(OsStr::new));
            assert_eq!(command.get_env(RESUME_TOKEN_ENV), issued.map(OsStr::new));
        }
    }

    #[test]
    fn overrides_can_remove_color_policy_but_cannot_add_a_resume_token() {
        let mut command = CommandBuilder::new("shell");
        ChildEnvironment::Overrides(&[
            ("NO_COLOR", None),
            ("TERM", Some("custom")),
            (RESUME_TOKEN_ENV, Some("untrusted")),
        ])
        .apply(&mut command, ColorOutput::Never)
        .unwrap();
        assert_eq!(command.get_env("TERM"), Some(OsStr::new("custom")));
        assert!(command.get_env("NO_COLOR").is_none());
        assert!(command.get_env(RESUME_TOKEN_ENV).is_none());
    }

    #[cfg(windows)]
    #[test]
    fn missing_path_does_not_restore_the_registry_path() {
        // Run only this test with PATH removed, leaving sibling tests untouched.
        const CHILD: &str = "LAZTTY_TEST_MISSING_PATH";
        if std::env::var_os(CHILD).is_none() {
            let child = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "session::spawn::tests::missing_path_does_not_restore_the_registry_path",
                ])
                .env(CHILD, "1")
                .env_remove("PATH")
                .output()
                .unwrap();
            assert!(child.status.success());
            assert!(String::from_utf8_lossy(&child.stdout).contains("1 passed"));
            return;
        }
        assert!(std::env::var_os("PATH").is_none());
        let mut command = CommandBuilder::new("shell");
        command.env("Path", "registry");
        ChildEnvironment::Overrides(&[])
            .apply(&mut command, ColorOutput::Auto)
            .unwrap();
        assert!(command.get_env("Path").is_none());
    }
}
