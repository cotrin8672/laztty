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
            generate_extended: false,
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
        terminal_settings: Default::default(),
        shell_env: Default::default(),
        filter: Default::default(),
    }))
}

fn hello(bridge: bool) -> Request {
    if bridge {
        Request::BridgeHello {
            version: wire::VERSION,
            build: "test".into(),
        }
    } else {
        Request::Hello {
            version: wire::VERSION,
            build: "test".into(),
        }
    }
}

fn hello_reply(pipe: &mut Pipe, bridge: bool) -> Reply {
    wire::write(pipe, &hello(bridge)).unwrap();
    wire::read(pipe).unwrap()
}

fn connect(pipe: &mut Pipe, bridge: bool, expected_desktop: bool) {
    assert!(matches!(hello_reply(pipe, bridge), Reply::Hello {
        version: wire::VERSION, build, host_desktop, ..
    } if build == "test" && host_desktop == expected_desktop));
}

fn poll(pipe: &mut Pipe) -> wire::WindowReply {
    write_live(
        pipe,
        Request::PollCells {
            after: None,
            resync: true,
        },
    );
    laztty_wire::WindowReader::default()
        .read(pipe, BINARY, wire::WindowPush::is_asset, |_| {
            panic!("unexpected WebView push without a mounted page")
        })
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
    write_live(pipe, Request::Command { layout, command });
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
        let local = !bridge && access == Access::Owner;
        connect(&mut window, bridge, local);
        assert!(matches!(
            control_request(&mut window, Request::Attach { name: NAME.into() }),
            Reply::Ok
        ));
        assert!(matches!(
            control_request(&mut window, Request::StartWindow),
            Reply::Ok
        ));
        let first = snapshot(poll(&mut window));
        assert_eq!(first.active, pane);
        write_live(&mut window, Request::LinkAt(point));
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
        connect(&mut control, bridge, local);
        let result = control_request(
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
            control_request(&mut control, Request::Close { name: NAME.into() }),
            Reply::Ok
        ));
        assert!(
            matches!(control_request(&mut control, Request::List), Reply::Sessions(names) if names.is_empty())
        );
        Flow {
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
        | Command::FocusTabById(_)
        | Command::RelativeTab(_)
        | Command::NewTab
        | Command::OpenSsh(_)
        | Command::Split(_)
        | Command::Open { .. }
        | Command::Adjust { .. }
        | Command::AdjustPane { .. }
        | Command::ClosePane(_)
        | Command::CloseTab { .. }
        | Command::CloseTabById(_)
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
        Request::CreateShared { .. }
        | Request::Create { .. }
        | Request::CreateAuto { .. }
        | Request::WatchView { .. }
        | Request::ListViews { .. }
        | Request::InvokeView { .. }
        | Request::ViewActionResult { .. } => Outcome::HostDesktop,
        Request::Command { command, .. } | Request::PaneCommand { command, .. } => {
            command_policy(command)
        }
        Request::List
        | Request::PrepareQuic { .. }
        | Request::AttachRemote(_)
        | Request::Attach { .. }
        | Request::WatchShellEvents(_)
        | Request::Close { .. }
        | Request::PollImages { .. }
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
        connect(&mut bridge, true, false);
        assert!(matches!(
            control_request(&mut bridge, Request::Attach { name: NAME.into() }),
            Reply::Ok
        ));
        for (request, expected) in [
            (
                Request::ListViews { name: NAME.into() },
                "window control requires a local logon owner",
            ),
            (
                Request::InvokeView {
                    name: NAME.into(),
                    session_id: "test".into(),
                    view_id: 1,
                    pane_id: None,
                    action: wire::ViewAction::ResetFontSize,
                },
                "window control requires a local logon owner",
            ),
            (
                Request::ViewActionResult {
                    ticket: 1,
                    error: None,
                },
                "window control requires a local logon owner",
            ),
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
            assert!(
                matches!(control_request(&mut bridge, request), Reply::Error(msg) if msg == expected)
            );
        }
        assert!(
            matches!(control_request(&mut bridge, Request::List), Reply::Sessions(names) if names == [NAME])
        );
        assert!(matches!(
            control_request(&mut bridge, Request::Close { name: NAME.into() }),
            Reply::Ok
        ));
    });
}

#[test]
fn ssh_window_stream_cannot_acknowledge_local_view_actions() {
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
        let (mut listener, mut bridge) = window_test_pair();
        let server = &h.server;
        let serving = tasks.spawn(move || {
            server.serve(
                &mut listener,
                Scope::SshShare,
                Access::Owner,
                std::process::id(),
            )
        });
        connect(&mut bridge, true, false);
        assert!(matches!(
            control_request(&mut bridge, Request::Attach { name: NAME.into() }),
            Reply::Ok
        ));
        assert!(matches!(
            control_request(&mut bridge, Request::StartWindow),
            Reply::Ok
        ));
        write_live(
            &mut bridge,
            Request::ViewActionResult {
                ticket: 1,
                error: None,
            },
        );
        // The invalid acknowledgment must close the stream, not be ignored and permit a new view.
        let result = wire::write_with(
            &mut bridge,
            &Request::PollCells {
                after: None,
                resync: true,
            },
            BINARY,
        )
        .and_then(|()| {
            wire::WindowReader::default()
                .read(&mut bridge, BINARY, |_| anyhow::bail!("unexpected push"))
        });
        drop(bridge);
        assert!(result.is_err());
        let error = serving.join().unwrap().err().unwrap();
        assert!(error.to_string().contains("not a local native window"));
    });
}

#[derive(Clone, Copy, Debug)]
struct MatrixPeer {
    scope: Scope,
    access: Access,
    bridge: bool,
}

const MATRIX_PEERS: [MatrixPeer; 5] = [
    MatrixPeer {
        scope: Scope::Logon,
        access: Access::Owner,
        bridge: false,
    },
    MatrixPeer {
        scope: Scope::SshShare,
        access: Access::Owner,
        bridge: false,
    },
    MatrixPeer {
        scope: Scope::SshShare,
        access: Access::Guest,
        bridge: false,
    },
    MatrixPeer {
        scope: Scope::SshShare,
        access: Access::Owner,
        bridge: true,
    },
    MatrixPeer {
        scope: Scope::SshShare,
        access: Access::Guest,
        bridge: true,
    },
];

impl MatrixPeer {
    fn host_desktop(self) -> bool {
        !self.bridge && self.access == Access::Owner
    }
}

const BINARY: wire::WireCodec = wire::WireCodec::Binary;

fn write_live(pipe: &mut Pipe, request: Request) {
    // Keep the protocol inventory exhaustive even where a request has a
    // dedicated connection or deliberately fails an operation-specific guard.
    let _ = request_policy(&request);
    wire::write_with(pipe, &request, BINARY).unwrap();
}

fn control_request(pipe: &mut Pipe, request: Request) -> Reply {
    write_live(pipe, request);
    wire::read_with(pipe, BINARY).unwrap()
}

#[track_caller]
fn expect_error(pipe: &mut Pipe, request: Request, text: &str) {
    let Reply::Error(message) = control_request(pipe, request) else {
        panic!("expected error {text:?}, not a successful reply");
    };
    assert_eq!(message, text);
}

fn attach_live(pipe: &mut Pipe, peer: MatrixPeer) {
    connect(pipe, peer.bridge, peer.host_desktop());
    assert!(matches!(
        control_request(pipe, Request::Attach { name: NAME.into() }),
        Reply::Ok
    ));
}

fn check_service_requests(pipe: &mut Pipe, peer: MatrixPeer, pane: u64) {
    assert!(
        matches!(control_request(pipe, Request::List), Reply::Sessions(names) if names == [NAME])
    );
    assert!(
        matches!(control_request(pipe, Request::AttachedSession), Reply::AttachedSession { name, id, ssh_share }
        if name == NAME && id == "test-1" && ssh_share == (peer.scope == Scope::SshShare))
    );
    let watch = wire::ShellEventFilter {
        user_vars: BTreeSet::from(["status".to_owned()]),
        command_finished: true,
        desktop_notifications: false,
    };
    assert!(matches!(
        control_request(pipe, Request::WatchShellEvents(watch)),
        Reply::Ok
    ));
    let invalid = wire::ShellEventFilter {
        user_vars: BTreeSet::from([String::new()]),
        command_finished: false,
        desktop_notifications: false,
    };
    expect_error(
        pipe,
        Request::WatchShellEvents(invalid),
        "invalid user variable name",
    );
    expect_error(
        pipe,
        Request::PollCells {
            after: None,
            resync: true,
        },
        "start a session window before requesting a view",
    );
    match control_request(
        pipe,
        Request::Control {
            name: NAME.into(),
            session_id: Some("test-1".into()),
            operation: Control::Panes {},
        },
    ) {
        Reply::Controlled(ControlReply::Panes { panes }) => {
            assert_eq!(panes.len(), 1, "{peer:?}");
            assert_eq!(panes[0].pane_id, pane, "{peer:?}");
        }
        Reply::Error(reason) => panic!("attached {peer:?} Control::Panes was rejected: {reason}"),
        _ => panic!("attached {peer:?} Control::Panes did not return a pane list"),
    }
    expect_error(
        pipe,
        Request::Control {
            name: NAME.into(),
            session_id: Some("old-instance".into()),
            operation: Control::Panes {},
        },
        &format!("session {NAME:?} has been replaced"),
    );
}

fn check_service_exceptions(pipe: &mut Pipe, peer: MatrixPeer) {
    for first_message in [
        Request::ShellJob {
            id: "fixture".into(),
            path: None,
        },
        hello(false),
        hello(true),
    ] {
        expect_error(pipe, first_message, "session handshake already completed");
    }
    let target = || wire::RecoveryTarget {
        name: NAME.into(),
        id: "unavailable".into(),
        generation: 1,
    };
    for request in [
        Request::ListRecoverable,
        Request::Recover {
            target: target(),
            launch: fixture(),
        },
        Request::Discard { target: target() },
    ] {
        expect_error(
            pipe,
            request,
            if peer.host_desktop() && peer.scope == Scope::Logon {
                "workspace storage unavailable"
            } else {
                "workspace recovery requires a local owner connection"
            },
        );
    }
    // These are distinct guards, not three matching `no attachment` results.
    let mut invalid_launch = fixture();
    invalid_launch.grid.0 = 0;
    expect_error(
        pipe,
        Request::Create {
            name: String::new(),
            launch: fixture(),
        },
        if peer.host_desktop() {
            "invalid session name"
        } else {
            "creating a session requires the host desktop"
        },
    );
    expect_error(
        pipe,
        Request::CreateAuto {
            launch: invalid_launch,
        },
        if peer.scope == Scope::Logon {
            "invalid session grid"
        } else {
            "automatic names require a local session"
        },
    );
    expect_error(
        pipe,
        Request::WatchView { hwnd: 0 },
        if peer.host_desktop() {
            "update window does not belong to the session client"
        } else {
            "watching a native window requires the host desktop"
        },
    );
    assert!(
        matches!(control_request(pipe, Request::List), Reply::Sessions(names) if names == [NAME])
    );
}

struct MatrixWindow<'a> {
    harness: &'a Harness,
    pipe: &'a mut Pipe,
    peer: MatrixPeer,
    pane_route: bool,
    reader: laztty_wire::WindowReader,
    view: Snapshot,
    seen: std::collections::HashSet<std::mem::Discriminant<Command>>,
}

fn read_view(reader: &mut laztty_wire::WindowReader, pipe: &mut Pipe) -> wire::WindowReply {
    reader
        .read(pipe, BINARY, wire::WindowPush::is_asset, |_| {
            panic!("unexpected WebView push without a mounted page")
        })
        .unwrap()
}

impl MatrixWindow<'_> {
    fn poll(&mut self) -> wire::WindowReply {
        write_live(
            self.pipe,
            Request::PollCells {
                after: None,
                resync: true,
            },
        );
        read_view(&mut self.reader, self.pipe)
    }

    #[track_caller]
    fn update(&mut self, expected: Option<&str>) {
        let reply = self.poll();
        assert_eq!(
            reply.notice.as_deref(),
            expected,
            "{:?}, pane route={}",
            self.peer,
            self.pane_route
        );
        let Reply::Snapshot(view) = reply.view else {
            panic!("expected resynchronized live view");
        };
        self.view = view;
    }

    fn focus(&mut self, focused: bool, epoch: u64) {
        write_live(self.pipe, Request::WindowFocus { focused, epoch });
        self.update(None);
    }

    #[track_caller]
    fn command(&mut self, command: Command, expected: Option<&str>) {
        self.seen.insert(std::mem::discriminant(&command));
        let source = self.view.active;
        let layout = Some(self.view.layout_revision);
        let request = if self.pane_route {
            // A pane command must come from the actual focused source, not a
            // fabricated pane id that enters the unrelated no-op branch.
            write_live(
                self.pipe,
                Request::Command {
                    layout,
                    command: Command::Input {
                        pane: source,
                        input: Input::Focus(true),
                        follow_selection: false,
                    },
                },
            );
            self.update(None);
            Request::PaneCommand {
                pane_id: source,
                command,
            }
        } else {
            Request::Command { layout, command }
        };
        write_live(self.pipe, request);
        self.update(expected);
    }

    fn running(&mut self, count: usize) {
        let deadline = Instant::now() + Duration::from_secs(15);
        while self.view.panes.len() < count {
            assert!(
                self.harness.receive(deadline),
                "{:?}: {count} live panes",
                self.peer
            );
            self.update(None);
        }
    }

    fn stale_link(&mut self) {
        let point = LinkPoint {
            pane: self.view.active,
            col: 0,
            row: 0,
            offset: 0,
            revision: u64::MAX,
            preceding: false,
        };
        write_live(self.pipe, Request::LinkAt(point));
        let reply = self.poll();
        assert!(reply.notice.is_none());
        let result = reply
            .link
            .expect("stale link request gets an explicit result");
        assert_eq!(result.point, point);
        assert!(result.link.is_none());
    }
}

fn check_view_requests(window: &mut MatrixWindow<'_>) {
    let pane = window.view.active;
    write_live(
        window.pipe,
        Request::Scroll {
            layout: window.view.layout_revision,
            scroll: wire::WheelScroll {
                pane,
                rows: 0.,
                shift: false,
                serial: Some(17),
            },
        },
    );
    window.update(None);
    assert!(
        window
            .view
            .scroll_ack
            .as_ref()
            .is_some_and(|ack| ack.serial == 17 && !ack.moved)
    );
    window.stale_link(); // the independent Flow pins a real URL on the same route
    write_live(
        window.pipe,
        Request::Webview(wire::PageRequest {
            pane,
            id: u64::MAX,
            generation: u64::MAX,
            action: wire::PageAction::Asset { request: 17 },
        }),
    );
    write_live(
        window.pipe,
        Request::ClipboardReply {
            id: u64::MAX,
            text: Some("unsolicited test reply".into()),
            part: None,
        },
    );
    let reply = window.poll();
    assert!(reply.notice.is_none() && reply.clipboard_read.is_none());
    assert!(matches!(reply.view, Reply::Snapshot(s) if s.active == pane && s.surfaces.is_empty()));
}

fn check_view_input_and_permissions(window: &mut MatrixWindow<'_>) {
    let pane = window.view.active;
    let paste = if window.peer.scope == Scope::Logon {
        "paste requires a focused pane"
    } else {
        "desktop clipboard paste is local only"
    };
    // No test reads or changes the OS clipboard: the native allowed route
    // reaches its missing-focus guard, the shared route is denied earlier.
    window.command(Command::PasteClipboard, Some(paste));
    let drop =
        (!window.peer.host_desktop()).then_some("native drag and drop requires the host desktop");
    window.command(
        Command::KittyDnd {
            pane,
            input: laztty_core::DndInput::Leave,
            fallback_paths: vec![],
        },
        drop,
    );
    let default = if window.peer.host_desktop() {
        fixture().default_command
    } else {
        vec![]
    };
    window.command(display_reload(default), None);
    let frame = window.view.panes.remove(0).frame.into_frame().unwrap();
    assert_eq!(frame.default_fg, COLOR);
    window.update(None);
    window.command(
        Command::Resize {
            grid: (81, 25),
            cell_px: (9, 18),
        },
        None,
    );
    window.command(Command::TakeSize, None);
    assert_eq!(window.view.grid, (81, 25));
    window.command(
        Command::Input {
            pane,
            input: Input::Focus(true),
            follow_selection: false,
        },
        None,
    );
    for input in [
        Input::Text("live-matrix".into()),
        Input::Key(Key::Enter, Modifiers::default()),
    ] {
        window.command(
            Command::Input {
                pane,
                input,
                follow_selection: false,
            },
            None,
        );
    }
    let deadline = Instant::now() + Duration::from_secs(15);
    while !screen(snapshot(window.poll()))
        .iter()
        .any(|line| line == "ACK[live-matrix]")
    {
        assert!(
            window.harness.receive(deadline),
            "PTY never acknowledged live command input"
        );
    }
    window.focus(true, 1);
    let expected = |window: &MatrixWindow<'_>, normal| {
        if window.pane_route {
            Some("a pane cannot decide program recovery")
        } else {
            normal
        }
    };
    window.command(
        Command::UseShell(pane),
        expected(window, Some("no pending program for this pane")),
    );
    window.command(
        Command::InspectProgram(pane),
        expected(window, Some("no pending program")),
    );
    window.command(
        Command::DecideProgram {
            id: u64::MAX,
            action: ProgramAction::Cancel,
        },
        expected(window, None),
    );
    window.command(
        Command::CancelPreparation(pane),
        expected(window, Some("no pending program")),
    );
    window.focus(false, 2);
    window.command(
        Command::InspectProgram(pane),
        expected(window, Some("program is not visible")),
    );
    window.command(
        Command::CopyOutput {
            pane: u64::MAX,
            col: 0,
            row: 0,
            scroll_offset: 0,
            screen_revision: 0,
        },
        Some("pane is not visible"),
    );
}

fn check_view_layout(window: &mut MatrixWindow<'_>) {
    let origin = window.view.active;
    let before = geometry(&window.view);
    let blocked = if window.pane_route {
        write_live(
            window.pipe,
            Request::Command {
                layout: Some(window.view.layout_revision),
                command: Command::Input {
                    pane: origin,
                    input: Input::Focus(false),
                    follow_selection: false,
                },
            },
        );
        window.update(None);
        Request::PaneCommand {
            pane_id: origin,
            command: Command::Split(Direction::Right),
        }
    } else {
        Request::Command {
            layout: Some(u64::MAX),
            command: Command::Split(Direction::Right),
        }
    };
    write_live(window.pipe, blocked);
    window.update((!window.pane_route).then_some("session layout has changed"));
    assert_eq!(
        geometry(&window.view),
        before,
        "stale/unfocused split may not mutate layout"
    );
    window.command(Command::Split(Direction::Right), None);
    window.running(2);
    let right = window.view.active;
    assert_ne!(origin, right);
    window.command(Command::FocusPane(origin), None);
    assert_eq!(window.view.active, origin);
    window.command(Command::FocusDirection(Direction::Right), None);
    assert_eq!(window.view.active, right);
    window.command(Command::FocusPane(origin), None);
    let before = geometry(&window.view);
    window.command(
        Command::Adjust {
            direction: Direction::Right,
            cells: 1,
        },
        None,
    );
    let adjusted = geometry(&window.view);
    assert_ne!(adjusted.panes, before.panes);
    window.command(
        Command::AdjustPane {
            pane: origin,
            direction: Direction::Right,
            cells: 1,
        },
        None,
    );
    assert_ne!(geometry(&window.view).panes, adjusted.panes);
    window.command(Command::ClosePane(right), None);
    assert_eq!(geometry(&window.view).panes.len(), 1);
    window.command(Command::NewTab, None);
    window.running(1);
    let second = window.view.active;
    assert_eq!(window.view.tabs, 2);
    window.command(
        Command::History {
            pane: origin,
            action: wire::HistoryAction::Search {
                foreground: None,
                background: None,
            },
        },
        Some("pane is not visible"),
    );
    window.command(Command::FocusTab(0), None);
    assert_eq!(window.view.active, origin);
    window.command(Command::RelativeTab(1), None);
    assert_eq!(window.view.active, second);
    window.command(Command::CloseTab { pane: second }, None);
    assert_eq!(window.view.tabs, 1);
    window.command(
        Command::Open {
            split: None,
            argv: fixture().argv,
            cwd: None,
        },
        None,
    );
    window.running(1);
    assert_eq!(window.view.tabs, 2);
    window.command(Command::OpenSsh(SSH_PROBE.parse().unwrap()), None);
    window.running(1);
    assert_eq!(window.view.tabs, 3);
    assert_eq!(
        window.view.labels[window.view.tab].ssh_host.as_deref(),
        Some(SSH_PROBE)
    );
    let closing = window.view.labels[0].id.expect("tab IDs are reported");
    window.command(Command::CloseTabById(closing), None);
    assert_eq!(window.view.tabs, 2);
    assert_eq!(
        window.seen.len(),
        25,
        "every Command variant must have a live probe"
    );
}

fn matrix_launch() -> (tempfile::TempDir, Launch) {
    // Use the repo's existing inert ssh.exe fixture; this never contacts a host.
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
    (directory, launch)
}

fn check_live_matrix(peer: MatrixPeer, pane_route: bool) {
    let mut h = Harness::new();
    h.server.scope = peer.scope;
    let (_directory, launch) = matrix_launch();
    let mut seed = None;
    h.ok(
        &mut seed,
        Request::Create {
            name: NAME.into(),
            launch,
        },
    );
    h.wait(&mut seed, ready_pid);
    let pane = h.snapshot(&mut seed).active;
    drop(seed);
    thread::scope(|tasks| {
        let server = &h.server;
        let connect = || {
            let (mut host, mut client) = window_test_pair();
            tasks.spawn(move || {
                let _ = server.serve(&mut host, peer.scope, peer.access, std::process::id());
            });
            attach_live(&mut client, peer);
            client
        };
        let mut connected = connect();
        check_service_requests(&mut connected, peer, pane);
        check_service_exceptions(&mut connected, peer);
        assert!(matches!(
            control_request(&mut connected, Request::StartWindow),
            Reply::Ok
        ));
        write_live(
            &mut connected,
            Request::PollCells {
                after: None,
                resync: true,
            },
        );
        let mut reader = laztty_wire::WindowReader::default();
        let view = snapshot(read_view(&mut reader, &mut connected));
        assert_eq!(view.active, pane);
        let mut window = MatrixWindow {
            harness: &h,
            pipe: &mut connected,
            peer,
            pane_route,
            reader,
            view,
            seen: Default::default(),
        };
        check_view_requests(&mut window);
        check_view_input_and_permissions(&mut window);
        check_view_layout(&mut window);
        let mut closer = connect();
        assert!(matches!(
            control_request(&mut closer, Request::Close { name: NAME.into() }),
            Reply::Ok
        ));
        assert!(
            matches!(control_request(&mut closer, Request::List), Reply::Sessions(names) if names.is_empty())
        );
        assert!(matches!(window.poll().view, Reply::Ended));
    });
}

#[test]
fn bridge_hello_cannot_select_a_logon_session_transport() {
    let h = Harness::new();
    thread::scope(|tasks| {
        let server = &h.server;
        let (mut host, mut client) = window_test_pair();
        tasks.spawn(move || {
            server
                .serve(&mut host, Scope::Logon, Access::Owner, std::process::id())
                .unwrap();
        });
        assert!(
            matches!(hello_reply(&mut client, true), Reply::Error(message) if message == "session handshake required")
        );
    });
}

#[test]
fn every_wire_variant_reaches_its_live_route_or_declared_exception() {
    for peer in MATRIX_PEERS {
        for pane_route in [false, true] {
            check_live_matrix(peer, pane_route);
        }
    }
}
