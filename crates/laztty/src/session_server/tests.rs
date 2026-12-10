use super::*;
use crate::session_wire::{Command, Input, Physical, Snapshot};
use laztty_core::{ColorOutput, Key, KeyAction, KeyModifiers, Modifiers, PhysicalKey};
use std::io::{Read, Write};
use std::time::{Duration, Instant};

const NAME: &str = "isolated-session-test";
const SSH_PROBE: &str = "ssh_profile_probe_child";
const SSH_PROBE_ENV: &str = "LAZTTY_TEST_SSH_PROFILE_PROBE";
const PTY_PROBE: &str = "session_server::tests::pty_probe_child";
const PTY_PROBE_ENV: &str = "LAZTTY_TEST_SESSION_PTY_PROBE";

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
fn configured_style_remains_on_reattach_and_applies_to_added_panes() {
    use crate::session_wire::LaunchStyle;
    use laztty_core::{CursorShape, Rgb};

    let harness = Harness::new();
    let mut launch = fixture();
    let foreground = Rgb {
        r: 19,
        g: 47,
        b: 71,
    };
    let background = Rgb {
        r: 13,
        g: 22,
        b: 26,
    };
    let cursor = Rgb {
        r: 100,
        g: 140,
        b: 200,
    };
    launch.style = Some(LaunchStyle {
        foreground: Some(foreground),
        background: Some(background),
        ansi: [None; 16],
        cursor: CursorShape::Beam,
        cursor_blinking: false,
        cursor_foreground: None,
        cursor_background: Some(cursor),
        cursor_border: None,
    });
    let mut first = None;
    harness.ok(
        &mut first,
        Request::Create {
            name: NAME.into(),
            launch,
        },
    );
    let original = harness.wait(&mut first, ready_pid);
    drop(first);
    let mut next = None;
    harness.ok(&mut next, Request::Attach { name: NAME.into() });
    assert_eq!(harness.wait(&mut next, ready_pid), original);

    let check_style = |snapshot: Snapshot| {
        let frame = snapshot
            .panes
            .into_iter()
            .next()
            .unwrap()
            .frame
            .into_frame()
            .unwrap();
        assert_eq!(frame.default_fg, foreground);
        assert_eq!(frame.default_bg, background);
        assert_eq!(frame.cursor_bg, cursor);
        let cursor = frame.cursor.unwrap();
        assert_eq!(cursor.shape, CursorShape::Beam);
        assert!(!cursor.blinking);
    };
    let initial = harness.snapshot(&mut next);
    let layout = initial.layout_revision;
    check_style(initial);
    harness.command(&mut next, Some(layout), Command::NewTab);
    assert_ne!(harness.wait(&mut next, ready_pid), original);
    check_style(harness.snapshot(&mut next));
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
    launch
        .env
        .push(("PATH".into(), path.into_string().unwrap()));
    launch.env.push((SSH_PROBE_ENV.into(), "1".into()));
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
        Command::Split(crate::config::Direction::Down),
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
    harness.command(
        &mut view,
        Some(local_tab.layout_revision),
        Command::Split(crate::config::Direction::Down),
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
        for &byte in &bytes[..len] {
            if !matches!(byte, b'\r' | b'\n') {
                line.push(byte);
                continue;
            }
            if line == b"QUIT" {
                return;
            }
            let text = std::str::from_utf8(&line).unwrap();
            write!(output, "ACK[{text}]\r\n").unwrap();
            output.flush().unwrap();
            line.clear();
        }
    }
}

#[test]
fn wheel_poll_carries_fractional_history_and_rejects_stale_or_replayed_steps() {
    let harness = Harness::new();
    // The prompt follows every log newline and emits no newline of its own.
    let script = concat!(
        "0..39 | ForEach-Object { [Console]::WriteLine(('row-{0:00}' -f $_)) }; ",
        "[Console]::Write('WHEEL-READY>'); [void][Console]::ReadLine()"
    );
    let launch = launch_fixture(
        ["powershell.exe", "-NoProfile", "-Command", script]
            .map(str::to_owned)
            .to_vec(),
    );
    let mut view = None;
    harness.ok(
        &mut view,
        Request::Create {
            name: NAME.into(),
            launch,
        },
    );
    let (pane, layout, revision) = harness.wait(&mut view, |snapshot| {
        let ids = (snapshot.active, snapshot.layout_revision, snapshot.revision);
        screen(snapshot)
            .iter()
            .any(|line| line == "WHEEL-READY>")
            .then_some(ids)
    });
    // A forced refresh still returns every field but shares the cells of the
    // previously captured view. The wheel steps below then change those cells.
    let mut refresh = || {
        let Reply::Snapshot(snapshot) = harness
            .server
            .request(&mut view, Request::Poll { after: None }, std::process::id())
            .unwrap()
        else {
            panic!("expected a full view");
        };
        snapshot.panes.into_iter().find(|p| p.id == pane).unwrap()
    };
    let first = refresh();
    let second = refresh();
    assert!(first.frame.shares_encoded_cells(&second.frame));

    let mut step = |after, layout, serial, rows, moved| {
        let input = Request::Scroll {
            after,
            layout,
            scroll: WheelScroll {
                pane,
                rows,
                shift: false,
                serial: Some(serial),
            },
        };
        let Reply::Snapshot(snapshot) = harness
            .server
            .request(&mut view, input, std::process::id())
            .unwrap()
        else {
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
    let a = initial.active;
    harness.command(&mut view, Some(initial.layout_revision), Command::NewTab);
    harness.wait(&mut view, ready_pid);
    let presented = harness.snapshot(&mut view);
    let b = presented.active;
    assert_ne!(a, b);

    // The window still presents B when the switch and the next keys are sent.
    harness.command(
        &mut view,
        Some(presented.layout_revision),
        Command::FocusTab(0),
    );
    let key = |action| Input::Physical {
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
    };
    for (input, follow_selection) in [
        (key(KeyAction::Press), true),
        // The window addresses a held key to its presented pane. The server
        // keeps the repeat and release with the pane that took the press.
        (key(KeyAction::Repeat), false),
        (key(KeyAction::Release), false),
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
    harness.wait(&mut view, |snapshot| {
        let active = snapshot.active;
        (active == a && screen(snapshot).iter().any(|line| line == "ACK[qqw]")).then_some(())
    });
    let layout = harness.snapshot(&mut view).layout_revision;
    harness.command(&mut view, Some(layout), Command::FocusTab(1));
    harness.enter_line(&mut view, b, "B");
    harness.wait(&mut view, |snapshot| {
        screen(snapshot)
            .iter()
            .any(|line| line == "ACK[keptB]")
            .then_some(())
    });
    harness.ok(&mut view, Request::Close { name: NAME.into() });
}

fn fixture() -> Launch {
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

fn launch_fixture(argv: Vec<String>) -> Launch {
    Launch {
        default_command: argv.clone(),
        kitty_graphics: Default::default(),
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

struct Harness {
    server: Server,
    ready: mpsc::Receiver<Arc<OutputWake>>,
}

impl Harness {
    fn new() -> Self {
        let (output, ready) = mpsc::channel();
        Self {
            server: Server {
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

    fn ok(&self, view: &mut Option<Attachment>, request: Request) {
        assert!(matches!(
            self.server
                .request(view, request, std::process::id())
                .unwrap(),
            Reply::Ok
        ));
    }

    fn command(&self, view: &mut Option<Attachment>, layout: Option<u64>, command: Command) {
        self.ok(view, Request::Command { layout, command });
    }

    fn snapshot(&self, view: &mut Option<Attachment>) -> Snapshot {
        match self
            .server
            .request(view, Request::Poll { after: None }, std::process::id())
            .unwrap()
        {
            Reply::Snapshot(snapshot) => snapshot,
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
    fn wait<T>(&self, view: &mut Option<Attachment>, inspect: impl Fn(Snapshot) -> Option<T>) -> T {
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

    fn receive(&self, deadline: Instant) -> bool {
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

fn ready_pid(snapshot: Snapshot) -> Option<u32> {
    screen(snapshot)
        .into_iter()
        .find_map(|line| line.strip_prefix("READY=")?.parse().ok())
}

fn screen(snapshot: Snapshot) -> Vec<String> {
    let pane = snapshot
        .panes
        .into_iter()
        .find(|pane| pane.id == snapshot.active)
        .unwrap();
    let frame = pane.frame.into_frame().unwrap();
    frame
        .cells
        .chunks(usize::from(frame.cols))
        .map(|line| {
            let line: String = line
                .iter()
                .filter(|cell| !cell.wide_spacer)
                .map(|cell| {
                    if cell.text.is_empty() {
                        " "
                    } else {
                        cell.text.as_str()
                    }
                })
                .collect();
            line.trim_end().to_string()
        })
        .collect()
}
