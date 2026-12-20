//! Transport parity after the named pipe has authenticated the peer. These
//! tests exercise both handshakes on real pipe handles, not OpenSSH itself.
use super::*;
use crate::session_pipe::tests::window_test_pair;
use crate::session_wire::{Control, ControlReply, LaunchStyle, LinkPoint, ProgramAction, Reload};
use laztty_core::{CursorShape, KittyGraphicsOptions, Rgb};
use laztty_session::Direction;
use std::collections::BTreeSet;

const COLOR: Rgb = Rgb {
    r: 31,
    g: 47,
    b: 59,
};

fn display_reload(default_command: Vec<String>) -> Command {
    Command::Reload(Box::new(Reload {
        style: LaunchStyle {
            foreground: Some(COLOR),
            background: None,
            ansi: [None; 16],
            cursor: CursorShape::Beam,
            cursor_blinking: false,
            cursor_foreground: None,
            cursor_background: None,
            cursor_border: None,
        },
        default_command,
        palette_changed: true,
        color: ColorOutput::Auto,
        kitty_graphics: KittyGraphicsOptions::default(),
        filter: Default::default(),
    }))
}

fn hello(bridge: bool) -> Request {
    if bridge {
        Request::BridgeHello {
            version: wire::VERSION,
            build: "test".into(),
            binary_wire: false,
            large_views: true,
        }
    } else {
        Request::Hello {
            version: wire::VERSION,
            build: "test".into(),
            binary_wire: false,
            large_views: true,
            workspace_recovery: false,
            program_resume: false,
        }
    }
}

fn call(pipe: &mut Pipe, request: Request) -> Reply {
    wire::write(pipe, &request).unwrap();
    wire::read(pipe).unwrap()
}

fn connect(pipe: &mut Pipe, bridge: bool) -> BTreeSet<String> {
    let reply = call(pipe, hello(bridge));
    let Reply::Hello { features, .. } = reply else {
        panic!("expected successful handshake");
    };
    features.into_iter().collect()
}

fn poll(pipe: &mut Pipe) -> wire::WindowReply {
    wire::write(pipe, &Request::Poll { after: None }).unwrap();
    laztty_wire::WindowReader::default()
        .read(
            pipe,
            wire::WireCodec::Json,
            wire::WindowPush::is_asset,
            |_| panic!("unexpected WebView push without a mounted page"),
        )
        .unwrap()
}

fn snapshot(reply: wire::WindowReply) -> Snapshot {
    assert!(reply.notice.is_none(), "{:?}", reply.notice);
    let Reply::Snapshot(snapshot) = reply.view else {
        panic!("expected a snapshot");
    };
    snapshot
}

fn wait_visible(h: &Harness, pipe: &mut Pipe, mut view: Snapshot, running: usize) -> Snapshot {
    let deadline = Instant::now() + Duration::from_secs(15);
    while view.panes.len() < running {
        assert!(h.receive(deadline), "waiting for {running} running PTYs");
        view = snapshot(poll(pipe));
    }
    view
}

fn send(pipe: &mut Pipe, layout: Option<u64>, command: Command) -> wire::WindowReply {
    wire::write(pipe, &Request::Command { layout, command }).unwrap();
    poll(pipe)
}

#[derive(Debug, PartialEq, Eq)]
struct GeometryState {
    grid: (u16, u16),
    active: u64,
    tab: usize,
    tabs: usize,
    panes: Vec<(u64, [u16; 4])>,
}

fn geometry(view: &Snapshot) -> GeometryState {
    let mut panes: Vec<_> = view
        .panes
        .iter()
        .map(|p| (p.id, p.rect))
        .chain(view.dormant.iter().map(|p| (p.id, p.rect)))
        .collect();
    panes.sort_unstable();
    GeometryState {
        grid: view.grid,
        active: view.active,
        tab: view.tab,
        tabs: view.tabs,
        panes,
    }
}

#[derive(Debug, PartialEq, Eq)]
struct Flow {
    features: BTreeSet<String>,
    geometries: Vec<GeometryState>,
    controls: serde_json::Value,
    program_feedback: Vec<Option<String>>,
}

fn flow(scope: Scope, access: Access, bridge: bool, cwd: &str) -> Flow {
    let mut h = Harness::new();
    h.server.scope = scope;
    let mut seed = None;
    h.ok(
        &mut seed,
        Request::Create {
            name: NAME.into(),
            launch: fixture(),
        },
    );
    h.wait(&mut seed, ready_pid);
    let pane = h.snapshot(&mut seed).active;
    let url = "https://example.org/index";
    let line = format!("follow {url} today");
    let expected = format!("ACK[{line}]");
    h.enter_line(&mut seed, pane, &line);
    let point = h.wait(&mut seed, |snapshot| {
        let revision = snapshot.panes[0].screen_revision?;
        let row = screen(snapshot).iter().position(|line| line == &expected)?;
        Some(LinkPoint {
            pane,
            col: 11,
            row: row as i32,
            offset: 0,
            revision,
            preceding: false,
        })
    });
    drop(seed);
    thread::scope(|tasks| {
        let server = &h.server;
        let (mut window_server, mut window) = window_test_pair();
        tasks.spawn(move || {
            let _ = server.serve(&mut window_server, scope, access, std::process::id());
        });
        let mut features = connect(&mut window, bridge);
        let local = !bridge && access == Access::Owner;
        assert_eq!(
            features.remove(wire::FEATURE_LOCAL_PASTE),
            local && scope == Scope::Logon
        );
        assert_eq!(features.remove(wire::FEATURE_KITTY_DND), local);
        assert_eq!(features.remove(wire::FEATURE_LOCAL_SESSION), local);
        assert!(features.contains(wire::FEATURE_ADJUST_PANE));
        assert!(matches!(
            call(&mut window, Request::Attach { name: NAME.into() }),
            Reply::Ok
        ));
        assert!(matches!(call(&mut window, Request::StartWindow), Reply::Ok));
        let first = snapshot(poll(&mut window));
        assert_eq!(first.active, pane);
        wire::write(&mut window, &Request::LinkAt(point)).unwrap();
        let link = poll(&mut window).link.expect("web-link result");
        assert_eq!(link.point, point);
        assert_eq!(link.link.unwrap().0, url);

        let mut expected_states = vec![geometry(&first)];
        let mut argv = fixture().argv;
        argv.push("--test-threads=1".into());
        let split = snapshot(send(
            &mut window,
            Some(first.layout_revision),
            Command::Open {
                split: Some(Direction::Right),
                argv: argv.clone(),
                cwd: Some(cwd.into()),
            },
        ));
        let split = wait_visible(&h, &mut window, split, 2);
        let split_state = geometry(&split);
        assert_eq!(split_state.panes.len(), 2);
        assert_ne!(split.active, pane);
        expected_states.push(split_state);
        let adjusted = snapshot(send(
            &mut window,
            Some(split.layout_revision),
            Command::AdjustPane {
                pane,
                direction: Direction::Right,
                cells: 2,
            },
        ));
        let resized = geometry(&adjusted);
        assert_ne!(resized.panes, expected_states.last().unwrap().panes);
        expected_states.push(resized);

        let tab = snapshot(send(
            &mut window,
            Some(adjusted.layout_revision),
            Command::Open {
                split: None,
                argv,
                cwd: Some(cwd.into()),
            },
        ));
        let tab = wait_visible(&h, &mut window, tab, 1);
        assert_eq!(tab.tabs, 2);
        expected_states.push(geometry(&tab));

        // Settings and shell validation remain on the host. On the bridge
        // this deliberately empty client default must be ignored.
        let mut settings = fixture().default_command;
        if bridge {
            settings.clear();
        }
        let mut outcome = snapshot(send(&mut window, None, display_reload(settings)));
        let current = outcome.panes.remove(0).frame.into_frame().unwrap();
        assert_eq!(current.default_fg, COLOR);

        // With no saved program, both paths must reach the same program-state
        // checks rather than fail based on owner/guest or transport.
        let program_feedback: Vec<_> = [
            Command::UseShell(tab.active),
            Command::InspectProgram(tab.active),
            Command::DecideProgram {
                id: u64::MAX,
                action: ProgramAction::Cancel,
            },
            Command::CancelPreparation(tab.active),
        ]
        .into_iter()
        .map(|command| send(&mut window, Some(tab.layout_revision), command).notice)
        .collect();

        assert_eq!(
            program_feedback[1].as_deref(),
            Some("program is not visible")
        );
        assert!(program_feedback[2].is_none());

        if bridge {
            let paste = send(&mut window, None, Command::PasteClipboard);
            assert_eq!(
                paste.notice.as_deref(),
                Some("desktop clipboard paste is local only")
            );
            let dnd = send(
                &mut window,
                None,
                Command::KittyDnd {
                    pane,
                    input: laztty_core::DndInput::Leave,
                    fallback_paths: Vec::new(),
                },
            );
            assert_eq!(
                dnd.notice.as_deref(),
                Some("native drag and drop requires the host desktop")
            );
        }

        let (mut control_server, mut control) = window_test_pair();
        tasks.spawn(move || {
            let _ = server.serve(&mut control_server, scope, access, std::process::id());
        });
        connect(&mut control, bridge);
        let result = call(
            &mut control,
            Request::Control {
                name: NAME.into(),
                session_id: None,
                operation: Control::Panes {},
            },
        );
        let Reply::Controlled(ControlReply::Panes { panes }) = result else {
            panic!("expected Control::Panes");
        };
        assert_eq!(panes.len(), 3);
        assert_eq!(
            panes
                .iter()
                .filter(|p| {
                    std::fs::canonicalize(&p.cwd).ok() == std::fs::canonicalize(cwd).ok()
                })
                .count(),
            2
        );
        let controls = serde_json::to_value(panes).unwrap();
        assert!(matches!(
            call(&mut control, Request::Close { name: NAME.into() }),
            Reply::Ok
        ));
        assert!(
            matches!(call(&mut control, Request::List), Reply::Sessions(names) if names.is_empty())
        );
        Flow {
            features,
            geometries: expected_states,
            controls,
            program_feedback,
        }
    })
}

#[test]
fn authenticated_local_and_bridge_commands_and_views_are_equal() {
    let folder = tempfile::tempdir().unwrap();
    let cwd = folder.path().to_str().unwrap();
    let owner = flow(Scope::Logon, Access::Owner, false, cwd);
    let shared = flow(Scope::SshShare, Access::Guest, true, cwd);
    assert_eq!(owner, shared);
    // Even a stdio bridge started in the server's own logon stays a bridge.
    assert_eq!(shared, flow(Scope::SshShare, Access::Owner, true, cwd));
}

/// Exhaustive, reviewable list of the protocol exceptions. A newly added
/// variant must be assigned a policy here rather than falling under a wildcard.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Outcome {
    Shared,
    Handshake,
    Recovery,
    HostDesktop,
    LocalClipboard,
    DisplayOnlyReload,
}

fn command_policy(command: &Command) -> Outcome {
    match command {
        Command::PasteClipboard => Outcome::LocalClipboard,
        Command::KittyDnd { .. } => Outcome::HostDesktop,
        Command::Reload(_) => Outcome::DisplayOnlyReload,
        Command::Resize { .. }
        | Command::Input { .. }
        | Command::FocusPane(_)
        | Command::UseShell(_)
        | Command::InspectProgram(_)
        | Command::DecideProgram { .. }
        | Command::FocusDirection(_)
        | Command::FocusTab(_)
        | Command::RelativeTab(_)
        | Command::NewTab
        | Command::OpenSsh(_)
        | Command::Split(_)
        | Command::Open { .. }
        | Command::Adjust { .. }
        | Command::AdjustPane { .. }
        | Command::ClosePane(_)
        | Command::CloseTab { .. }
        | Command::TakeSize
        | Command::History { .. }
        | Command::CopyOutput { .. }
        | Command::CancelPreparation(_) => Outcome::Shared,
    }
}

fn request_policy(request: &Request) -> Outcome {
    match request {
        Request::ShellJob { .. } | Request::Hello { .. } | Request::BridgeHello { .. } => {
            Outcome::Handshake
        }
        Request::ListRecoverable | Request::Recover { .. } | Request::Discard { .. } => {
            Outcome::Recovery
        }
        Request::Create { .. } | Request::CreateAuto { .. } | Request::WatchView { .. } => {
            Outcome::HostDesktop
        }
        Request::Command { command, .. } | Request::PaneCommand { command, .. } => {
            command_policy(command)
        }
        Request::List
        | Request::Attach { .. }
        | Request::WatchShellEvents(_)
        | Request::Close { .. }
        | Request::Poll { .. }
        | Request::PollCells { .. }
        | Request::Scroll { .. }
        | Request::StartWindow
        | Request::Webview(_)
        | Request::WindowFocus { .. }
        | Request::ClipboardReply { .. }
        | Request::Control { .. }
        | Request::AttachedSession
        | Request::LinkAt(_) => Outcome::Shared,
    }
}

#[test]
fn bridge_cannot_create_a_session_or_publish_a_native_host_window() {
    let mut h = Harness::new();
    h.server.scope = Scope::SshShare;
    let mut seed = None;
    h.ok(
        &mut seed,
        Request::Create {
            name: NAME.into(),
            launch: fixture(),
        },
    );
    thread::scope(|tasks| {
        let server = &h.server;
        let (mut listener, mut bridge) = window_test_pair();
        tasks.spawn(move || {
            let _ = server.serve(
                &mut listener,
                Scope::SshShare,
                Access::Owner,
                std::process::id(),
            );
        });
        connect(&mut bridge, true);
        assert!(matches!(
            call(&mut bridge, Request::Attach { name: NAME.into() }),
            Reply::Ok
        ));
        for (request, expected) in [
            (
                Request::WatchView { hwnd: 0 },
                "watching a native window requires the host desktop",
            ),
            (
                Request::Create {
                    name: "new-host-session".into(),
                    launch: fixture(),
                },
                "creating a session requires the host desktop",
            ),
            (
                Request::CreateAuto { launch: fixture() },
                "automatic names require a local session",
            ),
        ] {
            assert_eq!(request_policy(&request), Outcome::HostDesktop);
            assert!(matches!(call(&mut bridge, request), Reply::Error(msg) if msg == expected));
        }
        assert!(
            matches!(call(&mut bridge, Request::List), Reply::Sessions(names) if names == [NAME])
        );
        assert!(matches!(
            call(&mut bridge, Request::Close { name: NAME.into() }),
            Reply::Ok
        ));
    });
}

#[test]
fn every_wire_request_has_a_same_user_routing_case_or_named_exception() {
    let name = || "missing-session".to_string();
    let target = || wire::RecoveryTarget {
        name: name(),
        id: "unavailable".into(),
        generation: 1,
    };
    let mut cases = vec![
        Request::ShellJob {
            id: "fixture".into(),
            path: None,
        },
        hello(false),
        hello(true),
        Request::List,
        Request::ListRecoverable,
        Request::Recover {
            target: target(),
            launch: fixture(),
        },
        Request::Discard { target: target() },
        Request::Create {
            name: String::new(),
            launch: fixture(),
        },
        Request::Attach { name: name() },
        Request::WatchShellEvents(Default::default()),
        Request::WatchView { hwnd: 0 },
        Request::Close { name: name() },
        Request::Poll { after: None },
        Request::PollCells {
            after: None,
            resync: false,
        },
        Request::Scroll {
            after: None,
            layout: 0,
            scroll: wire::WheelScroll {
                pane: 0,
                rows: 1.,
                shift: false,
                serial: None,
            },
        },
        Request::StartWindow,
        Request::Webview(wire::PageRequest {
            pane: 0,
            id: 0,
            generation: 0,
            action: wire::PageAction::Closed,
        }),
        Request::WindowFocus {
            focused: false,
            epoch: 0,
            clipboard_transfer: false,
        },
        Request::ClipboardReply {
            id: 0,
            text: None,
            part: None,
        },
        Request::Control {
            name: name(),
            session_id: None,
            operation: Control::Panes {},
        },
        Request::CreateAuto { launch: fixture() },
        Request::AttachedSession,
        Request::LinkAt(LinkPoint {
            pane: 0,
            col: 0,
            row: 0,
            offset: 0,
            revision: 0,
            preceding: false,
        }),
    ];
    let commands = [
        Command::PasteClipboard,
        display_reload(fixture().default_command),
        Command::Resize {
            grid: (80, 24),
            cell_px: (9, 18),
        },
        Command::Input {
            pane: 0,
            input: Input::Focus(false),
            follow_selection: false,
        },
        Command::FocusPane(0),
        Command::UseShell(0),
        Command::InspectProgram(0),
        Command::DecideProgram {
            id: 0,
            action: ProgramAction::Cancel,
        },
        Command::FocusDirection(Direction::Right),
        Command::FocusTab(0),
        Command::RelativeTab(0),
        Command::NewTab,
        Command::OpenSsh("test-alias".parse().unwrap()),
        Command::Split(Direction::Right),
        Command::Open {
            split: None,
            argv: Vec::new(),
            cwd: None,
        },
        Command::Adjust {
            direction: Direction::Right,
            cells: 1,
        },
        Command::AdjustPane {
            pane: 0,
            direction: Direction::Right,
            cells: 1,
        },
        Command::ClosePane(0),
        Command::CloseTab { pane: 0 },
        Command::TakeSize,
        Command::History {
            pane: 0,
            action: wire::HistoryAction::Close,
        },
        Command::CopyOutput {
            pane: 0,
            col: 0,
            row: 0,
            scroll_offset: 0,
            screen_revision: 0,
        },
        Command::KittyDnd {
            pane: 0,
            input: laztty_core::DndInput::Leave,
            fallback_paths: Vec::new(),
        },
        Command::CancelPreparation(0),
    ];
    for command in commands {
        let copy = serde_json::from_value(serde_json::to_value(&command).unwrap()).unwrap();
        cases.push(Request::Command {
            layout: None,
            command,
        });
        cases.push(Request::PaneCommand {
            pane_id: 0,
            command: copy,
        });
    }
    let mut h = Harness::new();
    h.server.scope = Scope::SshShare;
    thread::scope(|tasks| {
        let server = &h.server;
        let peer = |remote| {
            let (mut host, mut client) = window_test_pair();
            tasks.spawn(move || {
                let _ = server.serve(
                    &mut host,
                    Scope::SshShare,
                    Access::Owner,
                    std::process::id(),
                );
            });
            connect(&mut client, remote);
            client
        };
        let mut local = peer(false);
        let mut remote = peer(true);
        for request in cases {
            let policy = request_policy(&request);
            let label = serde_json::to_value(&request).unwrap();
            let copy = serde_json::from_value(label.clone()).unwrap();
            let remote_reply = call(&mut remote, copy);
            let local_reply = call(&mut local, request);
            match (policy, remote_reply, local_reply) {
                // An invalid name and an unattached native HWND are rejected
                // by different guards; the separate test pins the bridge side.
                (Outcome::HostDesktop, Reply::Error(_), Reply::Error(_)) => (),
                (_, remote, local) => assert_eq!(
                    serde_json::to_value(remote).unwrap(),
                    serde_json::to_value(local).unwrap(),
                    "{label}; {policy:?}"
                ),
            }
        }
    });
}
