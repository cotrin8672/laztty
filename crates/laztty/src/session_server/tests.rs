mod control_layout;
mod dormant;
mod history;
mod parity;
mod recovery;
mod saved_workspace;

use super::session::PollOutcome;
use super::*;
use crate::session_wire::{Command, Input, Physical, Snapshot, WheelScroll};
use laztty_core::{ColorOutput, Key, KeyAction, KeyModifiers, Modifiers, PhysicalKey};
use std::io::{Read, Write};
use std::time::{Duration, Instant};

const NAME: &str = "isolated-session-test";
const SSH_PROBE: &str = "ssh_profile_probe_child";
const SSH_PROBE_ENV: &str = "LAZTTY_TEST_SSH_PROFILE_PROBE";
const PTY_PROBE: &str = "session_server::tests::pty_probe_child";
const PTY_PROBE_ENV: &str = "LAZTTY_TEST_SESSION_PTY_PROBE";
const ROUTING_TRACE: &str = "LAZTTY_TEST_ROUTING_TRACE";
const CONFIG_ENV: &str = "LAZTTY_TEST_CONFIG_ENV";

#[test]
fn ordinary_launch_reserves_a_free_name_and_reports_its_identity_to_the_owner() {
    let h = Harness::new();
    let occupied = h.server.reserve("session-test-2".into()).unwrap();
    let mut view = None;
    let create = Request::CreateAuto { launch: fixture() };
    h.ok(&mut view, create);
    let Reply::AttachedSession {
        name,
        id,
        ssh_share,
    } = h
        .server
        .request(&mut view, Request::AttachedSession, std::process::id())
        .unwrap()
    else {
        panic!("expected an attached session");
    };
    assert_eq!(name, "session-test-3");
    assert!(!ssh_share);
    assert_eq!(h.server.get(&name).unwrap().id(), id);
    assert!(h.server.reserve(name.as_str().into()).is_err());
    assert!(h.server.reserve(occupied.name.as_ref().into()).is_err());
    h.wait(&mut view, ready_pid);
    h.ok(&mut view, Request::Close { name });
}

#[test]
fn output_wakes_coalesce_and_rearm_before_processing() {
    let harness = Harness::new();
    let key = harness.server.reserve(NAME.into()).unwrap();
    let wake = Wake::new(key, harness.server.output.clone());
    for _ in 0..64 {
        wake.ready();
    }
    let queued = harness.ready.try_recv().unwrap();
    assert!(matches!(
        harness.ready.try_recv(),
        Err(mpsc::TryRecvError::Empty)
    ));
    harness.server.output_ready(&queued);
    wake.ready();
    assert!(Arc::ptr_eq(&queued, &harness.ready.try_recv().unwrap()));
}

#[test]
fn detached_session_keeps_its_children_and_reaps_the_last_pane() {
    let harness = Harness::new();
    let mut first = None;
    harness.ok(
        &mut first,
        Request::Create {
            name: NAME.into(),
            launch: fixture(),
        },
    );
    let start = harness.wait(&mut first, ready_pid);
    assert!(start > 0);
    let initial = harness.snapshot(&mut first);
    let a = initial.active;

    harness.command(&mut first, Some(initial.layout_revision), Command::NewTab);
    let mut second = None;
    harness.ok(&mut second, Request::Attach { name: NAME.into() });
    let b_pid = harness.wait(&mut second, ready_pid);
    assert_ne!(start, b_pid);
    let other = harness.snapshot(&mut second);
    let b = other.active;
    assert_ne!(a, b);

    harness.command(
        &mut first,
        Some(other.layout_revision),
        Command::FocusTab(0),
    );
    assert_eq!(harness.snapshot(&mut first).active, a);
    assert_eq!(harness.snapshot(&mut second).active, b);
    let stale = harness
        .server
        .request(
            &mut first,
            Request::Command {
                layout: Some(initial.layout_revision),
                command: Command::ClosePane(b),
            },
            std::process::id(),
        )
        .err()
        .unwrap();
    assert!(stale.to_string().contains("layout has changed"));

    const NEW_GRID: (u16, u16) = (70, 20);
    harness.command(
        &mut second,
        None,
        Command::Resize {
            grid: NEW_GRID,
            cell_px: (9, 18),
        },
    );
    assert_eq!(harness.snapshot(&mut second).grid, initial.grid);
    drop(first);
    assert_eq!(harness.snapshot(&mut second).grid, NEW_GRID);
    drop(second);

    let mut reattached = None;
    harness.ok(&mut reattached, Request::Attach { name: NAME.into() });
    let layout = harness.snapshot(&mut reattached).layout_revision;
    harness.command(&mut reattached, Some(layout), Command::FocusTab(1));
    assert_eq!(harness.wait(&mut reattached, ready_pid), b_pid);
    harness.command(
        &mut reattached,
        None,
        Command::Input {
            pane: b,
            input: Input::Paste("after attach\r\n".into()),
            follow_selection: false,
        },
    );
    harness.wait(&mut reattached, |snapshot| {
        screen(snapshot)
            .iter()
            .any(|line| line == "ACK[after attach]")
            .then_some(())
    });
    harness.enter_line(&mut reattached, b, "QUIT");
    harness.wait(&mut reattached, |snapshot| {
        (snapshot.tabs == 1 && snapshot.active == a).then_some(())
    });
    assert_eq!(harness.wait(&mut reattached, ready_pid), start);
    harness.enter_line(&mut reattached, a, "QUIT");
    drop(reattached);
    let deadline = Instant::now() + Duration::from_secs(15);
    while harness.server.get(NAME).is_ok() {
        assert!(
            harness.receive(deadline),
            "waiting for detached session to end"
        );
    }
}

#[test]
fn configured_style_matches_direct_and_named_sessions() {
    use crate::options::Options;
    use laztty_core::{CursorShape, Frame, Rgb, TerminalEvent, TerminalHooks, TerminalSession};

    let config_dir = tempfile::tempdir().unwrap();
    let path = config_dir.path().join("laztty.ts");
    std::fs::write(
        &path,
        r##"import { config } from "laztty";
        import { lazttyDark } from "laztty/themes";
        config({
            cursor: { style: "bar", blink: false },
            theme: {
                ...lazttyDark,
                foreground: "#132f47", background: "#0d161a",
                cursorText: "#225588", cursor: "#648cc8", cursorBorder: "#aa7733",
                palette: {
                    ...lazttyDark.palette,
                    black: "#000000", red: "#2468ac", green: "#020202", yellow: "#030303",
                    blue: "#040404", magenta: "#050505", cyan: "#060606", white: "#070707",
                },
            },
        });"##,
    )
    .unwrap();
    let options =
        Options::parse(["--config-file".into(), path.to_str().unwrap().into()].into_iter())
            .unwrap()
            .unwrap();
    let harness = Harness::new();
    let mut launch = fixture();
    let (notify, ready) = mpsc::channel();
    let direct = TerminalSession::spawn_with_hooks(
        launch.argv.clone(),
        launch.grid,
        launch.cell_px,
        launch.color,
        std::path::Path::new(&launch.cwd),
        &[(PTY_PROBE_ENV, Some("1"))],
        TerminalHooks {
            notify: move |event| {
                if matches!(event, TerminalEvent::Output) {
                    let _ = notify.send(());
                }
            },
            clipboard: None,
            kitty_graphics: Default::default(),
            terminal_settings: Default::default(),
            frame_mode: laztty_core::FrameMode::Cache,
            offline_orzma_apc: false,
        },
    )
    .unwrap();
    let style = options.launch_style();
    style.apply(&direct);
    let wait_direct = |marker: &str| {
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            let frame = direct.snapshot();
            let text = frame
                .cells
                .iter()
                .map(|cell| cell.text.as_str())
                .collect::<String>();
            if text.contains(marker) {
                return frame;
            }
            ready
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .unwrap();
        }
    };
    let rgb = |r, g, b| Rgb { r, g, b };
    let foreground = rgb(0x13, 0x2f, 0x47);
    let background = rgb(0x0d, 0x16, 0x1a);
    let check_style = |frame: Frame| {
        assert_eq!(frame.default_fg, foreground);
        assert_eq!(frame.default_bg, background);
        assert_eq!(frame.cursor_fg, rgb(0x22, 0x55, 0x88));
        assert_eq!(frame.cursor_bg, rgb(0x64, 0x8c, 0xc8));
        assert_eq!(frame.cursor_border, rgb(0xaa, 0x77, 0x33));
        let cursor = frame.cursor.unwrap();
        assert_eq!(cursor.shape, CursorShape::Beam);
        assert!(!cursor.blinking);
        assert_eq!(
            frame.cells.iter().find(|cell| cell.text == "§").unwrap().fg,
            rgb(0x24, 0x68, 0xac)
        );
    };
    wait_direct("READY=");
    direct.write(b"STYLE\r").unwrap();
    check_style(wait_direct("§"));
    // The cursor-only part of a reload still runs, without reapplying configured defaults.
    let live_foreground = rgb(0x11, 0x22, 0x33);
    direct.set_default_colors(Some(live_foreground), Some(background));
    style.apply_cursor(&direct);
    assert_eq!(direct.snapshot().default_fg, live_foreground);
    direct.shutdown();

    let legacy = serde_json::to_value(&launch).unwrap();
    assert!(legacy.get("style").is_none());
    assert!(
        serde_json::from_value::<Launch>(legacy)
            .unwrap()
            .style
            .is_none()
    );
    launch.style = Some(style);
    let mut request = Vec::new();
    wire::write(
        &mut request,
        &Request::Create {
            name: NAME.into(),
            launch,
        },
    )
    .unwrap();
    let mut first = None;
    harness.ok(&mut first, wire::read(&mut request.as_slice()).unwrap());
    let original = harness.wait(&mut first, ready_pid);
    // The older remote attachment inherits shared colors after detach.
    let mut guest = None;
    harness
        .server
        .request_as(
            &mut guest,
            Request::Attach { name: NAME.into() },
            std::process::id(),
            false,
        )
        .unwrap();
    let mut next = None;
    harness.ok(&mut next, Request::Attach { name: NAME.into() });
    assert_eq!(harness.wait(&mut next, ready_pid), original);

    let check_view = |view: &mut Option<Attachment>| {
        let pane = harness.snapshot(view).active;
        harness.enter_line(view, pane, "STYLE");
        harness.wait(view, |snapshot| {
            let frame = snapshot
                .panes
                .into_iter()
                .find(|p| p.id == pane)?
                .frame
                .into_frame()
                .unwrap();
            frame
                .cells
                .iter()
                .any(|cell| cell.text == "§")
                .then_some(frame)
        })
    };
    let initial = harness.snapshot(&mut next);
    let layout = initial.layout_revision;
    check_style(check_view(&mut next));
    harness.command(&mut next, Some(layout), Command::NewTab);
    assert_ne!(harness.wait(&mut next, ready_pid), original);
    check_style(check_view(&mut next));
    // A live reload affects both the running pane and subsequent launches.
    let foreground = rgb(31, 47, 59);
    let reload = |change_palette: bool| {
        let mut style = options.launch_style();
        style.foreground = Some(foreground);
        Command::Reload(Box::new(wire::Reload {
            default_command: fixture().argv,
            style,
            palette_changed: change_palette,
            color: options.color_output,
            kitty_graphics: options.kitty_graphics,
            terminal_settings: options.terminal_settings.clone(),
            shell_env: options.shell_env.clone(),
            filter: Default::default(),
        }))
    };
    let Command::Reload(mut invalid) = reload(true) else {
        unreachable!()
    };
    invalid.default_command.clear();
    assert!(
        harness
            .server
            .request(
                &mut first,
                Request::Command {
                    layout: None,
                    command: Command::Reload(invalid)
                },
                std::process::id()
            )
            .is_err()
    );
    harness.command(&mut first, None, reload(false));
    // A second GUI can change its own hooks but cannot override PTY defaults.
    harness.command(&mut next, None, reload(true));
    let unchanged = harness
        .snapshot(&mut next)
        .panes
        .remove(0)
        .frame
        .into_frame()
        .unwrap();
    assert_eq!(unchanged.default_fg, rgb(0x13, 0x2f, 0x47));
    drop(first);
    let Command::Reload(mut remote_display) = reload(true) else {
        unreachable!()
    };
    // These fields describe the remote GUI, not the host's launch defaults.
    remote_display.default_command.clear();
    harness.command(&mut guest, None, Command::Reload(remote_display));
    let wait_for_color = |view: &mut Option<Attachment>| {
        harness.wait(view, |snapshot| {
            let frame = snapshot
                .panes
                .into_iter()
                .next()?
                .frame
                .into_frame()
                .unwrap();
            (frame.default_fg == foreground).then_some(())
        });
    };
    wait_for_color(&mut next);
    let layout = harness.snapshot(&mut next).layout_revision;
    harness.command(&mut next, Some(layout), Command::NewTab);
    wait_for_color(&mut next);
    drop(next);
    // Only the oldest live view can change shared settings.
    drop(guest);
    let mut returning = None;
    harness.ok(&mut returning, Request::Attach { name: NAME.into() });
    let Command::Reload(mut reset) = reload(true) else {
        unreachable!()
    };
    reset.style = options.launch_style();
    harness.command(&mut returning, None, Command::Reload(reset));
    harness.wait(&mut returning, |snapshot| {
        let frame = snapshot
            .panes
            .into_iter()
            .next()?
            .frame
            .into_frame()
            .unwrap();
        (frame.default_fg == rgb(0x13, 0x2f, 0x47)).then_some(())
    });
    harness.ok(&mut returning, Request::Close { name: NAME.into() });
}

#[test]
fn ssh_profile_remains_on_split_and_local_tabs_keep_the_default_shell() {
    let directory = tempfile::tempdir().unwrap();
    let executable = std::env::current_exe().unwrap();
    let probe = directory.path().join("ssh.exe");
    if std::fs::hard_link(&executable, &probe).is_err() {
        std::fs::copy(executable, probe).unwrap();
    }
    let mut launch = fixture();
    let path = std::env::var_os("PATH").unwrap_or_default();
    let path = std::env::join_paths(
        std::iter::once(directory.path().to_path_buf()).chain(std::env::split_paths(&path)),
    )
    .unwrap();
    launch
        .env
        .retain(|(key, _)| !key.eq_ignore_ascii_case("PATH"));
    let inherited_path = path.into_string().unwrap();
    launch.env.push(("PATH".into(), inherited_path.clone()));
    launch
        .env
        .push(("LAZTTY_TEST_SSH_INHERITED_PATH".into(), inherited_path));
    launch.env.push((SSH_PROBE_ENV.into(), "1".into()));
    launch.env.push((CONFIG_ENV.into(), "inherited".into()));
    launch
        .shell_env
        .insert(CONFIG_ENV.into(), "configured".into());
    launch.shell_env.insert(
        "PATH".into(),
        directory
            .path()
            .join("absent")
            .to_string_lossy()
            .into_owned(),
    );
    launch.ssh_host = Some(SSH_PROBE.parse().unwrap());

    let harness = Harness::new();
    let mut view = None;
    harness.ok(
        &mut view,
        Request::Create {
            name: NAME.into(),
            launch,
        },
    );
    let ssh_ready = |snapshot: Snapshot| {
        assert_eq!(snapshot.labels[0].ssh_host.as_deref(), Some(SSH_PROBE));
        screen(snapshot)
            .into_iter()
            .find_map(|line| line.strip_prefix("SSH_READY=")?.parse::<u32>().ok())
    };
    let first_ssh = harness.wait(&mut view, ssh_ready);
    let initial = harness.snapshot(&mut view);
    harness.command(
        &mut view,
        Some(initial.layout_revision),
        Command::Split(laztty_session::Direction::Below),
    );
    let second_ssh = harness.wait(&mut view, ssh_ready);
    assert_ne!(first_ssh, second_ssh);
    let ssh_split = harness.snapshot(&mut view);
    assert_eq!(ssh_split.tabs, 1);
    assert_eq!(ssh_split.panes.len(), 2);

    harness.command(&mut view, Some(ssh_split.layout_revision), Command::NewTab);
    let first_local = harness.wait(&mut view, ready_pid);
    let local_tab = harness.snapshot(&mut view);
    assert_eq!(local_tab.tabs, 2);
    assert_eq!(local_tab.labels[1].ssh_host, None);
    harness.enter_line(&mut view, local_tab.active, "REPORT_CONFIG_ENV");
    harness.wait(&mut view, |snapshot| {
        screen(snapshot)
            .iter()
            .any(|line| line == "CONFIG-ENV=configured")
            .then_some(())
    });
    harness.command(
        &mut view,
        Some(local_tab.layout_revision),
        Command::Split(laztty_session::Direction::Below),
    );
    let second_local = harness.wait(&mut view, ready_pid);
    assert_ne!(first_local, second_local);
    assert_eq!(harness.snapshot(&mut view).panes.len(), 2);
    harness.ok(&mut view, Request::Close { name: NAME.into() });
}

#[test]
fn ssh_profile_probe_child() {
    if std::env::var_os(SSH_PROBE_ENV).is_none() {
        return;
    }
    assert_eq!(std::env::args().skip(1).collect::<Vec<_>>(), [SSH_PROBE],);
    assert_eq!(std::env::var(CONFIG_ENV).as_deref(), Ok("inherited"));
    assert_eq!(
        std::env::var_os("PATH"),
        std::env::var_os("LAZTTY_TEST_SSH_INHERITED_PATH")
    );
    // The test binary also serves as ssh.exe in the parent test. Write the
    // marker directly to the redirected console to bypass libtest capture.
    writeln!(std::io::stdout(), "\nSSH_READY={}", std::process::id()).unwrap();
    std::io::stdin().read_line(&mut String::new()).unwrap();
}

#[test]
fn pty_probe_child() {
    use windows_sys::Win32::System::Console::{
        ENABLE_VIRTUAL_TERMINAL_INPUT, GetStdHandle, STD_INPUT_HANDLE, SetConsoleMode,
    };

    if std::env::var_os(PTY_PROBE_ENV).is_none() {
        return;
    }
    // SAFETY: The probe changes the input mode of its own child console.
    assert_ne!(
        // SAFETY: Enables virtual terminal input on this test child's standard input handle.
        unsafe {
            SetConsoleMode(
                GetStdHandle(STD_INPUT_HANDLE),
                ENABLE_VIRTUAL_TERMINAL_INPUT,
            )
        },
        0,
        "{}",
        std::io::Error::last_os_error()
    );
    // Only the two synthetic routing probes request this trace. Preserve
    // partial input even if Enter never arrives and no ACK can be emitted.
    let mut trace = std::env::var_os(ROUTING_TRACE).map(|dir| {
        std::fs::File::create_new(
            std::path::PathBuf::from(dir).join(std::process::id().to_string()),
        )
        .unwrap()
    });
    let mut input = std::io::stdin().lock();
    let mut output = std::io::stdout().lock();
    write!(output, "\r\nREADY={}\r\n", std::process::id()).unwrap();
    output.flush().unwrap();
    let mut line = Vec::new();
    let mut bytes = [0; 256];
    loop {
        let len = input.read(&mut bytes).unwrap();
        if len == 0 {
            return;
        }
        if let Some(file) = trace.as_mut() {
            file.write_all(&bytes[..len]).unwrap();
        }
        for &byte in &bytes[..len] {
            if !matches!(byte, b'\r' | b'\n') {
                line.push(byte);
                continue;
            }
            if line == b"QUIT" {
                return;
            }
            if line == b"LEAVE_DIR" {
                std::env::set_current_dir("..").unwrap();
            }
            if line == b"REPORT_FOCUS" {
                write!(output, "\x1b[?1004h").unwrap();
            }
            if line == b"REPORT_KEYS" {
                // Report all keys, including event types. Return to legacy
                // input after the next line and print the escapes visibly.
                write!(output, "\x1b[=11u").unwrap();
            }
            if line.starts_with(b"\x1b[") {
                write!(output, "\x1b[=0u").unwrap();
                line.iter_mut()
                    .filter(|b| **b == 0x1b)
                    .for_each(|b| *b = b'^');
            }
            if line == b"STYLE" {
                write!(output, "\x1b[31m§\x1b[0m\r\n").unwrap();
            }
            if line == b"REPORT_CONFIG_ENV" {
                let value = std::env::var(CONFIG_ENV).unwrap_or_default();
                write!(output, "CONFIG-ENV={value}\r\n").unwrap();
            }
            if line == b"PROGRESS" {
                write!(output, "\x1b]9;4;1;75\x07").unwrap();
            }
            if line == b"WHEEL" {
                for row in 0..40 {
                    write!(output, "row-{row:02}\r\n").unwrap();
                }
                write!(output, "WHEEL-READY>").unwrap();
                output.flush().unwrap();
                line.clear();
                continue;
            }
            let text = if line == b"\x03" {
                "<ETX>"
            } else {
                std::str::from_utf8(&line).unwrap()
            };
            write!(output, "ACK[{text}]\r\n").unwrap();
            output.flush().unwrap();
            line.clear();
        }
    }
}

#[test]
fn shell_environment_reload_only_changes_new_pty_processes() {
    let harness = Harness::new();
    let mut view = None;
    let mut launch = fixture();
    launch.env.push((CONFIG_ENV.into(), "inherited".into()));
    launch.shell_env.insert(CONFIG_ENV.into(), "before".into());
    let command = launch.default_command.clone();
    harness.ok(
        &mut view,
        Request::Create {
            name: NAME.into(),
            launch,
        },
    );
    let previous_pid = harness.wait(&mut view, ready_pid);
    let opts = crate::options::Options::parse(["--no-config".to_string()].into_iter())
        .unwrap()
        .unwrap();
    let reload = wire::Reload {
        default_command: command,
        style: opts.launch_style(),
        palette_changed: false,
        color: opts.color_output,
        kitty_graphics: opts.kitty_graphics,
        terminal_settings: opts.terminal_settings.clone(),
        shell_env: std::collections::BTreeMap::from([(CONFIG_ENV.into(), "after".into())]),
        filter: Default::default(),
    };
    harness.command(&mut view, None, Command::Reload(Box::new(reload)));
    let old = harness.snapshot(&mut view);
    harness.enter_line(&mut view, old.active, "REPORT_CONFIG_ENV");
    harness.wait(&mut view, |snapshot| {
        screen(snapshot)
            .iter()
            .any(|line| line == "CONFIG-ENV=before")
            .then_some(())
    });
    harness.command(&mut view, Some(old.layout_revision), Command::NewTab);
    assert_ne!(harness.wait(&mut view, ready_pid), previous_pid);
    let new = harness.snapshot(&mut view);
    harness.enter_line(&mut view, new.active, "REPORT_CONFIG_ENV");
    harness.wait(&mut view, |snapshot| {
        screen(snapshot)
            .iter()
            .any(|line| line == "CONFIG-ENV=after")
            .then_some(())
    });
    harness.ok(&mut view, Request::Close { name: NAME.into() });
}

#[test]
fn wheel_poll_carries_fractional_history_and_rejects_stale_or_replayed_steps() {
    let harness = Harness::new();
    let mut view = None;
    harness.ok(
        &mut view,
        Request::Create {
            name: NAME.into(),
            launch: fixture(),
        },
    );
    harness.wait(&mut view, ready_pid);
    let initial = harness.snapshot(&mut view);
    // The prompt follows every log newline and emits no newline of its own.
    harness.enter_line(&mut view, initial.active, "WHEEL");
    let (pane, layout, revision) = harness.wait(&mut view, |snapshot| {
        let ids = (snapshot.active, snapshot.layout_revision, snapshot.revision);
        screen(snapshot)
            .iter()
            .any(|line| line == "WHEEL-READY>")
            .then_some(ids)
    });
    // A forced refresh still returns every field but shares the cells of the
    // previously captured view. The wheel steps below then change those cells.
    let refresh = || {
        let PollOutcome::Snapshot { snapshot, .. } = poll_view(&view, None) else {
            panic!("expected a full view");
        };
        snapshot.panes.into_iter().find(|p| p.id == pane).unwrap()
    };
    let first = refresh();
    let second = refresh();
    assert!(first.frame.shares_encoded_cells(&second.frame));

    let step = |after, layout, serial, rows, moved| {
        let a = view.as_ref().unwrap();
        a.session
            .scroll(
                a.id,
                layout,
                WheelScroll {
                    pane,
                    rows,
                    shift: false,
                    serial: Some(serial),
                },
            )
            .unwrap();
        let PollOutcome::Snapshot { snapshot, .. } = poll_view(&view, after) else {
            panic!("expected the updated viewport in the wheel poll");
        };
        let ack = snapshot.scroll_ack.unwrap();
        assert_eq!((ack.serial, ack.moved), (serial, moved));
        let pane = snapshot.panes.into_iter().find(|p| p.id == pane).unwrap();
        (pane.frame.into_frame().unwrap(), pane.history_rows)
    };
    let (fractional, history_rows) = step(Some(revision), layout, 1, 0.5, true);
    assert!(history_rows > 3);
    assert_eq!(
        (fractional.scroll_offset, fractional.scroll_fraction),
        (0, 0.5)
    );
    let preceding = fractional.preceding.unwrap();
    let row = |cells: &[laztty_core::Cell]| -> u32 {
        let text: String = cells.iter().map(|cell| cell.text.as_str()).collect();
        text.strip_prefix("row-").unwrap().parse().unwrap()
    };
    assert_eq!(
        row(&preceding.cells) + 1,
        row(&fractional.cells[..usize::from(fractional.cols)])
    );

    let (stale, _) = step(None, layout.wrapping_sub(1), 2, 2., false);
    assert_eq!((stale.scroll_offset, stale.scroll_fraction), (0, 0.5));
    let (duplicate, _) = step(None, layout, 2, 2., false);
    assert_eq!(
        (duplicate.scroll_offset, duplicate.scroll_fraction),
        (0, 0.5)
    );
    for (serial, rows, moved, offset) in [
        (3, 1_000., true, history_rows as usize),
        (4, 1., false, history_rows as usize),
        (5, -1_000., true, 0),
    ] {
        let (edge, _) = step(None, layout, serial, rows, moved);
        assert_eq!((edge.scroll_offset, edge.scroll_fraction), (offset, 0.));
        assert!(edge.preceding.is_none());
    }
}

#[test]
fn followed_input_reaches_the_tab_selected_just_before_it() {
    let trace = tempfile::tempdir().unwrap();
    let mut launch = fixture();
    launch
        .env
        .push((ROUTING_TRACE.into(), trace.path().to_str().unwrap().into()));
    let harness = Harness::new();
    let mut view = None;
    harness.ok(
        &mut view,
        Request::Create {
            name: NAME.into(),
            launch,
        },
    );
    let pid_a = harness.wait(&mut view, ready_pid);
    let initial = harness.snapshot(&mut view);
    let a = initial.active;
    harness.command(&mut view, Some(initial.layout_revision), Command::NewTab);
    let pid_b = harness.wait(&mut view, ready_pid);
    let presented = harness.snapshot(&mut view);
    let b = presented.active;
    assert_ne!(a, b);

    // The window still presents B when the switch and the next keys are sent.
    harness.command(
        &mut view,
        Some(presented.layout_revision),
        Command::FocusTab(0),
    );
    for (input, follow_selection) in [
        (physical_q(KeyAction::Press), true),
        // The window addresses a held key to its presented pane. The server
        // keeps the repeat and release with the pane that took the press.
        (physical_q(KeyAction::Repeat), false),
        (physical_q(KeyAction::Release), false),
        (Input::Text("w".into()), true),
        // Explicitly addressed input keeps its pane.
        (Input::Text("kept".into()), false),
        (Input::Key(Key::Enter, Modifiers::default()), true),
    ] {
        harness.command(
            &mut view,
            None,
            Command::Input {
                pane: b,
                input,
                follow_selection,
            },
        );
    }
    let wait_ack = |view: &mut Option<Attachment>, pane, expected: &str| {
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            let snapshot = harness.snapshot(view);
            let active = snapshot.active;
            if active == pane && screen(snapshot).iter().any(|line| line == expected) {
                return;
            }
            if !harness.receive(deadline) {
                let session = &view.as_ref().unwrap().session;
                let evidence = [(a, pid_a), (b, pid_b)].map(|(id, pid)| {
                    let input = std::fs::read(trace.path().join(pid.to_string()));
                    session.inspect_pane_for_test(id, |term| {
                        (id, pid, input, term.exited(), frame_rows(&term.snapshot()))
                    })
                });
                panic!(
                    "waiting for {expected} on pane {pane}, active {active}, (pane, pid, input bytes, exited, screen): {evidence:?}"
                );
            }
        }
    };
    wait_ack(&mut view, a, "ACK[qqw]");
    let layout = harness.snapshot(&mut view).layout_revision;
    harness.command(&mut view, Some(layout), Command::FocusTab(1));
    harness.enter_line(&mut view, b, "B");
    wait_ack(&mut view, b, "ACK[keptB]");
    harness.ok(&mut view, Request::Close { name: NAME.into() });
}

#[test]
fn tab_labels_report_ids_and_titles_and_close_by_id_closes_a_hidden_tab() {
    let harness = Harness::new();
    let mut view = None;
    harness.ok(
        &mut view,
        Request::Create {
            name: NAME.into(),
            launch: fixture(),
        },
    );
    harness.wait(&mut view, ready_pid);
    let first = harness.snapshot(&mut view);
    assert_eq!(first.labels.len(), 1);
    assert!(first.labels[0].id.is_some());
    assert!(first.labels[0].title.is_some());
    let first_id = first.labels[0].id.unwrap();
    harness.command(&mut view, Some(first.layout_revision), Command::NewTab);
    harness.wait(&mut view, ready_pid);
    let second = harness.snapshot(&mut view);
    assert_eq!(second.labels.len(), 2);
    assert_eq!(second.labels[0].id, Some(first_id));
    assert_ne!(second.labels[1].id, Some(first_id));
    assert!(second.labels[1].title.is_some());
    // Tab 0 is hidden now; closing it by ID must still close that tab.
    harness.command(
        &mut view,
        Some(second.layout_revision),
        Command::CloseTabById(first_id),
    );
    let after = harness.snapshot(&mut view);
    assert_eq!(after.tabs, 1);
    assert_eq!(after.labels.len(), 1);
    assert_ne!(after.labels[0].id, Some(first_id));
    harness.ok(&mut view, Request::Close { name: NAME.into() });
}

#[test]
fn focus_by_id_selects_that_tab_after_an_earlier_tab_closes() {
    let harness = Harness::new();
    let mut view = None;
    harness.ok(
        &mut view,
        Request::Create {
            name: NAME.into(),
            launch: fixture(),
        },
    );
    harness.wait(&mut view, ready_pid);
    for _ in 0..2 {
        let layout = harness.snapshot(&mut view).layout_revision;
        harness.command(&mut view, Some(layout), Command::NewTab);
        harness.wait(&mut view, ready_pid);
    }
    let listed = harness.snapshot(&mut view);
    let ids: Vec<u64> = listed
        .labels
        .iter()
        .map(|label| label.id.unwrap())
        .collect();
    assert_eq!(ids.len(), 3);
    // Another connection closes the first tab after this list was taken.
    harness.command(
        &mut view,
        Some(listed.layout_revision),
        Command::CloseTabById(ids[0]),
    );
    // The list still puts the middle tab at index 1, which now names the
    // last tab. An index from that list is refused as stale...
    assert!(
        harness
            .server
            .request(
                &mut view,
                Request::Command {
                    layout: Some(listed.layout_revision),
                    command: Command::FocusTab(1),
                },
                std::process::id(),
            )
            .is_err()
    );
    // ...while the ID still names the middle tab.
    harness.command(
        &mut view,
        Some(listed.layout_revision),
        Command::FocusTabById(ids[1]),
    );
    let after = harness.snapshot(&mut view);
    assert_eq!(after.tabs, 2);
    let active = after
        .labels
        .iter()
        .position(|label| label.id == Some(ids[1]))
        .expect("the middle tab is still open");
    assert_eq!(after.tab, active);
    // A tab that is gone is ignored rather than mapped to another index.
    harness.command(&mut view, None, Command::FocusTabById(ids[0]));
    assert_eq!(harness.snapshot(&mut view).tab, active);
    harness.ok(&mut view, Request::Close { name: NAME.into() });
}

#[test]
fn background_tab_pty_output_keeps_foreground_view_revision_unchanged() {
    let harness = Harness::new();
    let mut view = None;
    harness.ok(
        &mut view,
        Request::Create {
            name: NAME.into(),
            launch: fixture(),
        },
    );
    harness.wait(&mut view, ready_pid);
    let initial = harness.snapshot(&mut view);
    let bg_pane = initial.active;

    harness.command(&mut view, Some(initial.layout_revision), Command::NewTab);
    harness.wait(&mut view, ready_pid);
    let fg_snap = harness.snapshot(&mut view);
    assert_ne!(fg_snap.active, bg_pane);
    let fg_rev = fg_snap.revision;
    let attachment = view.as_ref().unwrap();
    let wake = attachment.session.view_wake(attachment.id).unwrap();
    let session = Arc::clone(&attachment.session);
    let diagnostics = || {
        session.inspect_pane_for_test(bg_pane, |term| {
            (frame_rows(&term.snapshot()), term.exited())
        })
    };
    let mut ack = laztty_core::HistorySearch::new("ACK[BG_ONLY]".into(), Default::default());
    let wake_seq = wake.seq();

    // Wait for the child's complete reply without selecting the hidden tab.
    // An unrelated or partial write can wake the server before the ACK.
    harness.enter_line(&mut view, bg_pane, "BG_ONLY");
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        assert!(
            harness.receive(deadline),
            "waiting for ACK[BG_ONLY], last (screen, exited): {:?}",
            diagnostics()
        );
        // This fixture uses plain output without synchronized rendering or
        // throttling, so the worker has queued its redraw before answering.
        // snapshot() would acknowledge a redraw before the server can see it.
        if session.inspect_pane_for_test(bg_pane, |term| term.search_match_text(&mut ack).is_some())
        {
            break;
        }
    }
    // The ACK may have been published while we were handling an earlier wake.
    while let Ok(event) = harness.ready.try_recv() {
        harness.server.output_ready(&event);
    }

    assert_eq!(wake.seq(), wake_seq);
    assert!(matches!(
        poll_view(&view, Some(fg_rev)),
        PollOutcome::Unchanged { .. }
    ));

    // Switching to Tab 0 shows that the background pane processed its PTY output.
    harness.command(
        &mut view,
        Some(fg_snap.layout_revision),
        Command::FocusTab(0),
    );
    assert!(wake.seq() > wake_seq);
    harness.wait(&mut view, |snapshot| {
        screen(snapshot)
            .iter()
            .any(|line| line == "ACK[BG_ONLY]")
            .then_some(())
    });

    // Edge FocusDirection (1 pane in Tab 0) must still wake long-poll to clear selection_pending.
    let seq_before_edge = wake.seq();
    harness.command(
        &mut view,
        Some(fg_snap.layout_revision),
        Command::FocusDirection(laztty_session::Direction::Left),
    );
    assert!(wake.seq() > seq_before_edge);

    // Switch back to Tab 1 and trigger OSC 9;4 progress in background Tab 0: labels must update & wake.
    let tab0_snap = harness.snapshot(&mut view);
    harness.command(
        &mut view,
        Some(tab0_snap.layout_revision),
        Command::FocusTab(1),
    );
    let fg_after_switch = harness.snapshot(&mut view);
    let seq_before_progress = wake.seq();
    harness.enter_line(&mut view, bg_pane, "PROGRESS");
    let deadline = Instant::now() + Duration::from_secs(15);
    let fg_updated = loop {
        assert!(
            harness.receive(deadline),
            "waiting for background progress wake (75%), last labels: {:?}, \
             expected ACK[PROGRESS], last (screen, exited): {:?}",
            harness.snapshot(&mut view).labels,
            diagnostics()
        );
        if let PollOutcome::Snapshot { snapshot, .. } =
            poll_view(&view, Some(fg_after_switch.revision))
            && snapshot
                .labels
                .first()
                .and_then(|label| label.progress)
                .is_some_and(|p| p.percent == Some(75))
        {
            break snapshot;
        }
    };
    assert!(fg_updated.revision > fg_after_switch.revision);
    assert!(wake.seq() > seq_before_progress);

    harness.ok(&mut view, Request::Close { name: NAME.into() });
}

#[test]
fn view_wake_long_poll_wakes_on_notify_close_and_sideband() {
    use super::view::ViewWake;
    use std::sync::Arc;

    // 1. ViewWake notifies immediately across threads and times out cleanly when idle.
    let wake = Arc::new(ViewWake::default());
    let seen = wake.seq();
    let idle_start = Instant::now();
    wake.wait_timeout(seen, Duration::from_millis(25));
    assert!(idle_start.elapsed() >= Duration::from_millis(15));

    let waker = Arc::clone(&wake);
    let seen2 = wake.seq();
    let t = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(10));
        waker.notify();
    });
    let wake_start = Instant::now();
    wake.wait_timeout(seen2, Duration::from_secs(2));
    assert!(wake_start.elapsed() < Duration::from_millis(500));
    assert!(wake.seq() > seen2);
    t.join().unwrap();

    wake.close();
    assert!(wake.is_closed());

    // 2. Session sideband (focus_window / dnd / close) wakes an attached view cleanly.
    let harness = Harness::new();
    let mut view = None;
    harness.ok(
        &mut view,
        Request::Create {
            name: NAME.into(),
            launch: fixture(),
        },
    );
    harness.wait(&mut view, ready_pid);
    let (session, attach_id) = {
        let attachment = view.as_ref().unwrap();
        (Arc::clone(&attachment.session), attachment.id)
    };
    let session_wake = session.view_wake(attach_id).unwrap();
    let seq0 = session_wake.seq();
    session.focus_window(attach_id, true, 1).unwrap();
    assert!(session_wake.seq() > seq0);

    // Simulated output_ready wakes for pending DnD without bumping view revision.
    let rev_before = harness.snapshot(&mut view).revision;
    let seq1 = session_wake.seq();
    session.push_dnd_for_test(attach_id, 999, laztty_core::DndEvent::PaneEnded);
    session.output_ready();
    assert!(session_wake.seq() > seq1);
    assert!(matches!(
        poll_view(&view, Some(rev_before)),
        PollOutcome::Unchanged { .. }
    ));
    assert!(!session.take_dnd(attach_id).is_empty());

    // Session::close wakes waiters immediately with closed=true.
    session.close().unwrap();
    assert!(session_wake.is_closed());
}

fn physical_q(action: KeyAction) -> Input {
    Input::Physical {
        event: Physical {
            key: PhysicalKey::Q.code(),
            action,
            modifiers: KeyModifiers::default(),
            consumed_modifiers: KeyModifiers::default(),
            unshifted: Some('q'),
            text: Some("q".into()),
            composing: false,
            legacy_interrupt: false,
        },
        legacy: None,
        mods: Modifiers::default(),
    }
}

pub(super) fn fixture() -> Launch {
    let executable = std::env::current_exe().unwrap().into_os_string();
    let mut launch = launch_fixture(vec![
        executable.into_string().unwrap(),
        "--exact".into(),
        PTY_PROBE.into(),
        "--nocapture".into(),
    ]);
    launch.env.push((PTY_PROBE_ENV.into(), "1".into()));
    launch
}

pub(super) fn launch_fixture(argv: Vec<String>) -> Launch {
    Launch {
        program_resume: false,
        resume_auto: false,
        default_command: argv.clone(),
        kitty_graphics: Default::default(),
        terminal_settings: Default::default(),
        shell_env: Default::default(),
        argv,
        ssh_host: None,
        cwd: std::env::current_dir()
            .unwrap()
            .to_string_lossy()
            .into_owned(),
        env: std::env::vars_os()
            .filter_map(|(key, value)| Some((key.into_string().ok()?, value.into_string().ok()?)))
            .collect(),
        grid: (80, 24),
        cell_px: (9, 18),
        color: ColorOutput::Auto,
        style: None,
    }
}

mod persistence;

pub(super) struct Harness {
    pub(super) server: Server,
    ready: mpsc::Receiver<Arc<OutputWake>>,
}

fn poll_view(view: &Option<Attachment>, after: Option<u64>) -> PollOutcome {
    let a = view.as_ref().unwrap();
    a.session.poll_view(a.id, after, None).unwrap()
}

impl Harness {
    pub(super) fn new() -> Self {
        let (output, ready) = mpsc::channel();
        Self {
            server: Server {
                quic: Default::default(),
                elevated: || Ok(false),
                frozen: Default::default(),
                scope: crate::session_pipe::Scope::Logon,
                store: None,
                build: "test".into(),
                instance: "test".into(),
                sessions: Mutex::default(),
                next_session: AtomicU64::new(1),
                next_attachment: AtomicU64::new(1),
                output,
            },
            ready,
        }
    }

    pub(super) fn ok(&self, view: &mut Option<Attachment>, request: Request) {
        assert!(matches!(
            self.server
                .request(view, request, std::process::id())
                .unwrap(),
            Reply::Ok
        ));
    }

    pub(super) fn command(
        &self,
        view: &mut Option<Attachment>,
        layout: Option<u64>,
        command: Command,
    ) {
        self.ok(view, Request::Command { layout, command });
    }

    pub(super) fn snapshot(&self, view: &mut Option<Attachment>) -> Snapshot {
        match poll_view(view, None) {
            PollOutcome::Snapshot { snapshot, .. } => snapshot,
            _ => panic!("expected live session snapshot"),
        }
    }

    fn enter_line(&self, view: &mut Option<Attachment>, pane: u64, line: &str) {
        for input in [
            Input::Text(line.into()),
            Input::Key(Key::Enter, Modifiers::default()),
        ] {
            self.command(
                view,
                None,
                Command::Input {
                    pane,
                    input,
                    follow_selection: false,
                },
            );
        }
    }

    #[track_caller]
    pub(super) fn wait<T>(
        &self,
        view: &mut Option<Attachment>,
        inspect: impl Fn(Snapshot) -> Option<T>,
    ) -> T {
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            if let Some(result) = inspect(self.snapshot(view)) {
                return result;
            }
            assert!(
                self.receive(deadline),
                "waiting for PTY output, last screen: {:?}",
                screen(self.snapshot(view))
            );
        }
    }

    pub(super) fn receive(&self, deadline: Instant) -> bool {
        if let Ok(wake) = self
            .ready
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
        {
            self.server.output_ready(&wake);
            true
        } else {
            false
        }
    }
}

pub(super) fn ready_pid(snapshot: Snapshot) -> Option<u32> {
    screen(snapshot)
        .into_iter()
        .find_map(|line| line.strip_prefix("READY=")?.parse().ok())
}

fn screen(snapshot: Snapshot) -> Vec<String> {
    let Some(pane) = snapshot
        .panes
        .into_iter()
        .find(|pane| pane.id == snapshot.active)
    else {
        assert!(
            snapshot
                .dormant
                .iter()
                .any(|pane| pane.id == snapshot.active)
        );
        return Vec::new();
    };
    let frame = pane.frame.into_frame().unwrap();
    frame_rows(&frame)
}

pub(super) fn frame_rows(frame: &laztty_core::Frame) -> Vec<String> {
    frame
        .cells
        .chunks(usize::from(frame.cols))
        .map(|row| {
            row.iter()
                .filter(|cell| !cell.wide_spacer)
                .map(|cell| {
                    if cell.text.is_empty() {
                        " "
                    } else {
                        cell.text.as_str()
                    }
                })
                .collect::<String>()
                .trim_end()
                .to_string()
        })
        .collect()
}

/// A private one-shot window transport. The last connection owns the test server.
pub(crate) fn window_client() -> Result<crate::session_client::SessionClient> {
    let h = Harness::new();
    let (mut server_pipe, pipe) = session_pipe::tests::window_test_pair();
    let server = Arc::new(h.server);
    let output = Arc::downgrade(&server);
    thread::spawn(move || {
        for wake in h.ready {
            let Some(server) = output.upgrade() else {
                break;
            };
            server.output_ready(&wake);
        }
    });
    thread::spawn(move || {
        let _ = server.serve(
            &mut server_pipe,
            Scope::Logon,
            Access::Owner,
            std::process::id(),
        );
        if let Ok(session) = server.get(NAME) {
            let _ = session.close();
        }
    });
    crate::session_client::SessionClient::from_local_pipe(pipe, Scope::Logon, "test")
}

pub(crate) fn drop_fixture(
    command: Vec<String>,
    left: &std::path::Path,
    right: &std::path::Path,
) -> Result<(crate::session_client::SessionClient, u64, u64)> {
    let mut client = window_client()?;
    let mut launch = launch_fixture(command.clone());
    launch.cwd = left.to_string_lossy().into_owned();
    client.execute(Request::Create {
        name: NAME.into(),
        launch,
    })?;
    let control = |client: &mut crate::session_client::SessionClient, operation| {
        client.request(Request::Control {
            name: NAME.into(),
            session_id: None,
            operation,
        })
    };
    let Reply::Controlled(wire::ControlReply::Panes { panes }) =
        control(&mut client, wire::Control::Panes {})?
    else {
        bail!("missing initial pane list");
    };
    let [left_pane] = panes.as_slice() else {
        bail!("expected one initial pane");
    };
    let left_id = left_pane.pane_id;
    let Reply::Controlled(wire::ControlReply::Created {
        pane_id: right_id, ..
    }) = control(
        &mut client,
        wire::Control::Split {
            select: false,
            pane_id: left_id,
            direction: laztty_session::Direction::Right,
            argv: command,
            cwd: Some(right.to_string_lossy().into_owned()),
        },
    )?
    else {
        bail!("split pane missing");
    };
    client.execute(Request::Command {
        layout: None,
        command: wire::Command::FocusPane(right_id),
    })?;
    Ok((client, left_id, right_id))
}

#[test]
fn view_control_requires_current_session_and_registered_native_window() {
    let mut h = Harness::new();
    let mut attached = None;
    h.ok(
        &mut attached,
        Request::Create {
            name: NAME.into(),
            launch: fixture(),
        },
    );
    let mut controller = None;
    let list = |h: &Harness, controller: &mut Option<Attachment>| {
        h.server.request(
            controller,
            Request::ListViews { name: NAME.into() },
            std::process::id(),
        )
    };
    let Reply::Views(listing) = list(&h, &mut controller).unwrap() else {
        panic!("views")
    };
    assert!(listing.views.is_empty()); // Attach alone is neither an authenticated HWND nor a running window.
    let ask = |session_id: String| Request::InvokeView {
        name: NAME.into(),
        session_id,
        view_id: attached.as_ref().unwrap().id,
        pane_id: None,
        action: wire::ViewAction::ResetFontSize,
    };
    for (session_id, expected) in [
        (String::from("stale"), "replaced"),
        (listing.session_id, "unknown local window view"),
    ] {
        assert!(
            h.server
                .request(&mut controller, ask(session_id), std::process::id())
                .err()
                .unwrap()
                .to_string()
                .contains(expected)
        );
    }
    h.server.scope = Scope::SshShare;
    assert!(list(&h, &mut controller).is_err());
    h.ok(&mut attached, Request::Close { name: NAME.into() });
}

#[test]
fn view_control_routes_to_one_registered_native_window_without_cross_view_ack() {
    use windows_sys::Win32::{
        Foundation::HWND,
        UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow, WS_POPUP},
    };
    struct HiddenWindow(HWND);
    impl HiddenWindow {
        fn new() -> Self {
            // SAFETY: STATIC is a system predefined class; all pointers not used are null.
            // The hidden window is owned and destroyed on this test thread.
            let hwnd = unsafe {
                CreateWindowExW(
                    0,
                    windows_sys::w!("STATIC"),
                    windows_sys::w!(""),
                    WS_POPUP,
                    0,
                    0,
                    1,
                    1,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null(),
                )
            };
            assert!(!hwnd.is_null());
            Self(hwnd)
        }
    }
    impl Drop for HiddenWindow {
        fn drop(&mut self) {
            // SAFETY: only this owned native window is destroyed, on its creating thread.
            unsafe { DestroyWindow(self.0) };
        }
    }
    let h = Harness::new();
    let mut first = None;
    let mut second = None;
    h.ok(
        &mut first,
        Request::Create {
            name: NAME.into(),
            launch: fixture(),
        },
    );
    h.ok(&mut second, Request::Attach { name: NAME.into() });
    let a = first.as_ref().unwrap();
    let b = second.as_ref().unwrap();
    let windows = [HiddenWindow::new(), HiddenWindow::new()];
    let session = &a.session;
    for (view, hwnd) in [(a, &windows[0]), (b, &windows[1])] {
        session
            .watch_view(view.id, hwnd.0 as usize as u64, std::process::id())
            .unwrap();
        session.start_view_actions(view.id);
    }
    let listing = session.list_views().unwrap();
    assert_eq!(
        listing
            .views
            .iter()
            .map(|view| view.view_id)
            .collect::<Vec<_>>(),
        [a.id, b.id]
    );
    let mut controller = None;
    let bad = Request::InvokeView {
        name: NAME.into(),
        session_id: session.id().into(),
        view_id: b.id,
        pane_id: None,
        action: wire::ViewAction::SetCursorColor {
            color: Some("#123".into()),
        },
    };
    let error = h
        .server
        .request(&mut controller, bad, std::process::id())
        .err()
        .unwrap();
    assert!(error.to_string().contains("expected #RRGGBB"));
    assert!(session.take_view_action(b.id).is_none());
    std::thread::scope(|tasks| {
        let response =
            tasks.spawn(|| session.invoke_view(b.id, None, wire::ViewAction::IncreaseFontSize));
        let deadline = Instant::now() + Duration::from_secs(5);
        let wake = session.view_wake(b.id).unwrap();
        let command = loop {
            let seq = wake.seq();
            if let Some(command) = session.take_view_action(b.id) {
                break command;
            }
            assert!(Instant::now() < deadline, "view never received invocation");
            wake.wait_timeout(seq, deadline.saturating_duration_since(Instant::now()));
        };
        assert_eq!(command.action, wire::ViewAction::IncreaseFontSize);
        assert!(session.take_view_action(a.id).is_none());
        session
            .finish_view_action(a.id, command.ticket, Some("unrelated".into()))
            .unwrap();
        assert!(!response.is_finished());
        session
            .finish_view_action(b.id, command.ticket, None)
            .unwrap();
        response.join().unwrap().unwrap();
    });
    drop(second);
    h.ok(&mut first, Request::Close { name: NAME.into() });
}
