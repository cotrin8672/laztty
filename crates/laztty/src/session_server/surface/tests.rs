use super::*;
use crate::{
    session_server::{SessionKey, guest_can_request},
    session_wire::{
        Command, LinkPoint, NativePageEvent, PageAction, PagePush, Request, WindowPush,
    },
};
use laztty_session::PaneRect;
use laztty_surface::{ORZMA_SOCK_ENV, ORZMA_TOKEN_ENV};
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Write},
    time::Duration,
};
use uds_windows::UnixStream;

const WAIT: Duration = Duration::from_secs(5);

#[test]
fn guest_webview_opt_in_does_not_grant_desktop_access() {
    assert!(guest_can_request(&Request::EnableWebviews));
    assert!(!guest_can_request(&Request::Command {
        layout: Some(1),
        command: Command::PasteClipboard
    }));
    assert!(!guest_can_request(&Request::PaneCommand {
        pane_id: 2,
        command: Command::PasteClipboard
    }));
    assert!(!guest_can_request(&Request::LinkAt(LinkPoint {
        pane: 2,
        col: 0,
        row: 0,
        offset: 0,
        revision: 1,
        preceding: false,
    })));
}

#[test]
fn apc_is_enabled_only_for_logon_scope() {
    assert!(apc_enabled(Scope::Logon));
    assert!(!apc_enabled(Scope::SshShare));
}

#[test]
fn logon_guest_does_not_receive_the_owners_apc_view() {
    use crate::session_server::tests::{Harness, ORZMA_PROBE_ENV, fixture};
    let h = Harness::new();
    let name = "orzma-logon-owner";
    let mut launch = fixture();
    launch.env.push((ORZMA_PROBE_ENV.into(), "1".into()));
    let mut owner = None;
    h.ok(
        &mut owner,
        Request::Create {
            name: name.into(),
            launch,
        },
    );
    let attachment = owner.as_ref().unwrap();
    let session = Arc::clone(&attachment.session);
    let sink = || -> super::super::window::PushSink { Arc::new(|_, _| true) };
    session.subscribe_webviews(attachment.id, sink()).unwrap();
    let shown = h.wait(&mut owner, |snapshot| {
        snapshot
            .surfaces
            .iter()
            .any(|surface| surface.apc_offline)
            .then_some(snapshot)
    });
    assert_eq!(shown.surfaces.len(), 1);
    assert_eq!(shown.panes.len(), 1);
    let pane = shown.panes.into_iter().next().unwrap();
    assert_eq!(pane.id, shown.surfaces[0].pane);
    let frame = pane.frame.into_frame().unwrap();
    assert_eq!(frame.webviews.len(), 1);
    assert_eq!(frame.webviews[0].id, shown.surfaces[0].instance);

    // Exercise the non-owner projection in the same live Logon session. Even
    // a subscribed attachment must not receive the owner's APC placement.
    let guest = h
        .server
        .attach_as(Arc::clone(&session), false, Access::Guest)
        .unwrap();
    session.subscribe_webviews(guest.id, sink()).unwrap();
    let mut guest = Some(guest);
    let blocked = h.snapshot(&mut guest);
    assert_eq!(blocked.active, pane.id);
    assert!(blocked.surfaces.is_empty());
    assert_eq!(blocked.panes.len(), 1);
    let pane = blocked.panes.into_iter().next().unwrap();
    assert!(pane.frame.into_frame().unwrap().webviews.is_empty());
    h.ok(&mut owner, Request::Close { name: name.into() });
}

#[test]
fn offline_apc_does_not_extend_legacy_guest_subscription() {
    let sink = || -> super::super::window::PushSink { Arc::new(|_, _| true) };
    let mut normal = Surfaces::default();
    normal.subscribe(1, sink(), Access::Owner);
    assert!(normal.apc.is_empty());

    let mut enabled = Surfaces::new(true);
    enabled.subscribe(1, sink(), Access::Guest);
    assert!(enabled.apc.is_empty());
    assert!(enabled.subscribers.contains_key(&1));
    enabled.subscribe(2, sink(), Access::Owner);
    enabled.subscribe(3, sink(), Access::Owner);
    assert_eq!(enabled.apc.keys().copied().collect::<Vec<_>>(), [2, 3]);
    enabled.detach(2);
    assert!(!enabled.apc.contains_key(&2));
    assert!(enabled.apc.contains_key(&3));
    enabled.detach(3);
    assert!(enabled.apc.is_empty());
}

#[test]
fn offline_page_keeps_one_visible_asset_route_and_retires_with_its_document() {
    const PANE: u64 = 17;
    const INSTANCE: &str = "00000000000000010000000000000002";
    const HTML: &str = "<p>offline document</p>";
    let document = Arc::new(laztty_core::ApcDocument::new(HTML.into(), false).unwrap());
    let lookup = |pane: u64, instance: &str| {
        (pane == PANE && instance == INSTANCE).then(|| document.clone())
    };
    let (tx, rx) = mpsc::channel();
    let subscriber = Arc::new(Connection::new(Arc::new(move |push, _| {
        tx.send(push).is_ok()
    })));
    let mut view = apc::View::default();
    let mut frame = Vec::new();
    let mut placement = laztty_core::WebviewPlacement {
        id: INSTANCE.into(),
        cols: 13,
        rows: 4,
        zindex: 0,
        ..Default::default()
    };
    assert!(!view.project(PANE, &placement, &document, &mut frame));
    placement.zindex = -1;
    assert!(view.project(PANE, &placement, &document, &mut frame));
    let surface = frame.pop().unwrap();
    assert_eq!(surface.pane, PANE);
    assert_eq!(surface.instance, INSTANCE);
    assert!(surface.apc_offline && surface.interactive);
    assert!(!surface.spec.bridged() && surface.spec.preload().is_empty());
    assert!(surface.keys.is_empty() && surface.url.is_none());
    let request = |pane, generation, action| PageRequest {
        pane,
        id: surface.id,
        generation,
        action,
    };
    let asset = |number, url: &str| PageAction::Asset {
        request: number,
        url: url.into(),
    };
    let url = surface.spec.url();
    assert_eq!(url, format!("orzma://apc-{INSTANCE}/index.html"));
    assert!(url::Url::parse(&format!("https://{INSTANCE}/index.html")).is_err());
    assert!(url::Url::parse(&format!("https://apc-{INSTANCE}/index.html")).is_ok());
    assert!(!view.request(&subscriber, &request(PANE + 1, 4, asset(1, url)), lookup));
    for (number, target, expected) in [(2, url.to_owned(), 200), (3, format!("{url}?other"), 403)] {
        assert!(view.request(
            &subscriber,
            &request(PANE, 4, asset(number, &target)),
            lookup
        ));
        let push = rx.recv_timeout(WAIT).unwrap();
        assert_eq!((push.pane, push.id, push.generation), (PANE, surface.id, 4));
        let PagePush::Asset {
            request,
            status,
            bytes,
            ..
        } = push.action
        else {
            panic!("expected an asset response");
        };
        assert_eq!((request, status), (number, expected));
        assert_eq!(bytes, if status == 200 { HTML.as_bytes() } else { b"" });
    }
    assert!(view.request(&subscriber, &request(PANE, 4, PageAction::Closed), lookup));
    assert!(view.request(&subscriber, &request(PANE, 4, asset(4, url)), lookup));
    view.begin_snapshot(|pane, instance| lookup(pane, instance).is_some());
    assert!(view.request(&subscriber, &request(PANE, 5, asset(5, url)), lookup));
    assert!(matches!(rx.try_recv(), Err(mpsc::TryRecvError::Empty)));
    assert!(view.project(PANE, &placement, &document, &mut frame));
    assert_eq!(frame.pop().unwrap().id, surface.id);
    assert!(view.request(&subscriber, &request(PANE, 5, asset(6, url)), lookup));
    assert_eq!(rx.recv_timeout(WAIT).unwrap().generation, 5);

    view.begin_snapshot(|_, _| false);
    assert!(!view.request(&subscriber, &request(PANE, 6, asset(7, url)), |_, _| None));
}

#[test]
fn last_foreground_subscriber_wins_until_blur_or_detach() {
    let mut s = Surfaces::default();
    s.subscribe(1, Arc::new(|_, _| true), Access::Owner);
    s.focus(1, true, 1);
    s.focus(2, true, 3);
    assert_eq!(s.target(), Some(1));
    s.subscribe(2, Arc::new(|_, _| true), Access::Owner);
    assert!(!s.focus(2, false, 2));
    assert_eq!(s.target(), Some(2));
    s.focus(1, false, 2);
    assert_eq!(s.target(), Some(2));
    s.focus(1, true, 3);
    assert_eq!(s.target(), Some(1));
    s.detach(1);
    assert_eq!(s.target(), Some(2));
    s.focus(2, false, 4);
    assert_eq!(s.target(), None);
}

struct Client(BufReader<UnixStream>);
impl Client {
    fn send(&mut self, request: Value) {
        writeln!(self.0.get_mut(), "{request}").unwrap();
    }
    fn read(&mut self) -> Value {
        let mut line = String::new();
        self.0.read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap()
    }
}

#[track_caller]
fn next(state: &mut Surfaces, terminal: &TerminalSession) {
    let pane = state.panes.get_mut(&1).unwrap();
    let event = pane.events.recv_timeout(WAIT).unwrap();
    pane.socket_event(terminal, event);
}

fn subscribe(
    state: &mut Surfaces,
    id: u64,
    terminal: &TerminalSession,
) -> (Surface, mpsc::Receiver<WindowPush>) {
    let (tx, rx) = mpsc::channel();
    state.subscribe(
        id,
        Arc::new(move |push, _| tx.send(push).is_ok()),
        Access::Owner,
    );
    let (frame, history) = terminal.frame_with_history(false);
    let pane = PanePlacement {
        id: 1,
        rect: PaneRect {
            x: 0,
            y: 0,
            w: 80,
            h: 24,
        },
    };
    let mut snapshot = [(pane, frame, history)];
    let pages = state.snapshot(id, &mut snapshot, (8, 16), None);
    assert_eq!(pages.len(), 1);
    assert_eq!(snapshot[0].1.webviews[0].id, pages[0].instance);
    (pages.into_iter().next().unwrap(), rx)
}

#[test]
fn headless_registration_survives_gui_churn_and_rpc_numbers_are_document_local() {
    let terminal = TerminalSession::spawn(
        vec!["cmd.exe".into(), "/d".into(), "/q".into()],
        80,
        24,
        || {},
    )
    .unwrap();
    let (tx, _) = mpsc::channel();
    let wake = Wake::new(
        SessionKey {
            name: "session-orzma".into(),
            id: 1,
        },
        tx,
    );
    let mut state = Surfaces::default();
    let mut env = Vec::new();
    let source = Source::new(clipboard::Clipboard::default().source(), &wake, &mut env);
    let env: BTreeMap<_, _> = env.into_iter().collect();
    let socket = UnixStream::connect(&env[ORZMA_SOCK_ENV]).unwrap();
    socket.set_read_timeout(Some(WAIT)).unwrap();
    socket.set_write_timeout(Some(WAIT)).unwrap();
    let mut cli = Client(BufReader::new(socket));
    cli.send(json!({"op":"hello","token":env[ORZMA_TOKEN_ENV]}));
    cli.send(json!({"op":"register","kind":"inline","html":"<input>"}));
    source.bind(1, &mut state);
    next(&mut state, &terminal); // Registered
    let registered = cli.read();
    let instance = registered["instance"].as_str().unwrap();
    next(&mut state, &terminal); // AssetRegistered
    cli.send(
        json!({"op":"laztty.mount","instance":instance,"reqId":"m","rows":3,"cols":7,
        "viewport":{"row":1,"col":2},"offset":{"x":6,"y":4},"zindex":10}),
    );
    next(&mut state, &terminal);
    assert_eq!(cli.read()["ok"], true);
    next(&mut state, &terminal); // Mounted
    let (frame, history) = terminal.frame_with_history(false);
    assert!(frame.webviews[0].viewport_fixed);
    assert_eq!(frame.webviews[0].offset_x, 6);
    let pane = PanePlacement {
        id: 1,
        rect: PaneRect {
            x: 0,
            y: 0,
            w: 80,
            h: 24,
        },
    };
    let mut denied = [(pane, frame, history)];
    assert!(state.snapshot(3, &mut denied, (8, 16), None).is_empty());
    assert!(denied[0].1.webviews.is_empty());

    let (a, first) = subscribe(&mut state, 1, &terminal);
    let (b, second) = subscribe(&mut state, 2, &terminal);
    assert_eq!(a.id, b.id);
    let request = |state: &mut Surfaces, view: u64, generation: u64, action: PageAction| {
        let subscriber = &state.subscribers[&view];
        state
            .panes
            .get_mut(&1)
            .unwrap()
            .request(
                &terminal,
                view,
                subscriber,
                matches!(action, PageAction::Focus(true)),
                PageRequest {
                    pane: 1,
                    id: a.id,
                    generation,
                    action,
                },
            )
            .unwrap();
    };
    request(
        &mut state,
        1,
        1,
        PageAction::Asset {
            request: 11,
            url: a.spec.url().to_owned(),
        },
    );
    assert!(
        matches!(first.recv_timeout(WAIT).unwrap().action,PagePush::Asset{request:11,status:200,bytes,..} if bytes==b"<input>")
    );
    request(
        &mut state,
        2,
        1,
        PageAction::Asset {
            request: 1,
            url: "orzma://another/index.html".into(),
        },
    );
    assert!(
        matches!(second.recv_timeout(WAIT).unwrap().action,PagePush::Asset{status:403|404,bytes,..} if bytes.is_empty())
    );
    request(&mut state, 1, 1, PageAction::Ready);
    request(&mut state, 2, 1, PageAction::Ready);
    assert_eq!(cli.read()["active"], true);
    let call = || {
        PageAction::Protocol(NativePageEvent::Call {
            page_req: "o0".into(),
            method: "load".into(),
            params: Value::Null,
        })
    };
    request(&mut state, 1, 1, call());
    request(&mut state, 2, 1, call());
    let old = cli.read();
    let live = cli.read();
    assert_ne!(old["reqId"], live["reqId"]);
    state.detach(1);
    next(&mut state, &terminal); // expired earlier relay
    assert!(first.try_recv().is_err());
    // Keep GUI B's call pending through more unanswered calls than the
    // upstream mount quota. Every detach has to reclaim its own calls alone.
    for view in 5..8 {
        let (_, client) = subscribe(&mut state, view, &terminal);
        for i in 0..17 {
            let action = PageAction::Protocol(NativePageEvent::Call {
                page_req: format!("o{i}"),
                method: "pending".into(),
                params: Value::Null,
            });
            request(&mut state, view, 1, action);
        }
        assert!(
            matches!(client.recv_timeout(WAIT).unwrap().action,PagePush::Reply{page_req,outcome:Err(reason)} if page_req=="o16" && reason=="overloaded")
        );
        for _ in 0..16 {
            assert_eq!(cli.read()["method"], "pending");
        }
        state.detach(view);
        for _ in 0..16 {
            next(&mut state, &terminal);
        }
        assert!(client.try_recv().is_err());
    }
    let (_, replacement) = subscribe(&mut state, 4, &terminal);
    request(&mut state, 4, 1, call());
    let new = cli.read();
    for (item, value) in [(&old, 1), (&new, 4), (&live, 2)] {
        cli.send(json!({"op":"reply","reqId":item["reqId"],"ok":true,"value":value}));
    }
    next(&mut state, &terminal);
    next(&mut state, &terminal);
    for (receiver, value) in [(&replacement, 4), (&second, 2)] {
        let push = receiver.recv_timeout(WAIT).unwrap();
        assert!(
            matches!(push.action,PagePush::Reply{page_req,outcome:Ok(v)} if page_req=="o0" && v==value)
        );
        assert!(receiver.try_recv().is_err());
    }
    request(&mut state, 4, 1, PageAction::Closed);
    request(&mut state, 4, 1, call()); // stale generation must not reach CLI
    request(&mut state, 4, 2, PageAction::Ready);
    // CLI focus is routed to the last foreground projection only. Turning
    // input off clears focus and subsequent CLI focus must be ignored.
    state.panes.get_mut(&1).unwrap().socket_state(Some(2), true);
    cli.send(json!({"op":"focus","instance":instance}));
    next(&mut state, &terminal);
    assert_eq!(cli.read()["focused"], true);
    assert!(matches!(
        second.recv_timeout(WAIT).unwrap().action,
        PagePush::Focus(true)
    ));
    assert!(replacement.try_recv().is_err());
    // Switching the other GUI must leave the owner alone. Switching the
    // owner releases the socket even though its page remains visible.
    state.release_focus(4, 1);
    let blurred = |state: &Surfaces| {
        state.panes[&1]
            .listener
            .socket_host()
            .unwrap()
            .focus_matches(None)
    };
    assert!(!blurred(&state));
    state.release_focus(2, 1);
    next(&mut state, &terminal);
    assert!(blurred(&state));
    assert_eq!(cli.read()["focused"], false);

    // Leave the pane after the click, before draining its FocusChanged.
    request(&mut state, 2, 1, PageAction::Focus(true));
    assert!(!blurred(&state));
    state.release_focus(2, 1);
    assert!(blurred(&state));
    next(&mut state, &terminal);
    next(&mut state, &terminal);
    assert_eq!(cli.read()["focused"], true);
    assert_eq!(cli.read()["focused"], false);
    assert!(second.try_recv().is_err());
    cli.send(json!({"op":"focus","instance":instance}));
    next(&mut state, &terminal);
    assert_eq!(cli.read()["focused"], true);
    assert!(matches!(
        second.recv_timeout(WAIT).unwrap().action,
        PagePush::Focus(true)
    ));
    cli.send(json!({"op":"laztty.update","instance":instance,"reqId":"u","interactive":false}));
    next(&mut state, &terminal);
    let replies = [cli.read(), cli.read()];
    assert!(replies.iter().any(|v| v["reqId"] == "u" && v["ok"] == true));
    assert!(replies.iter().any(|v| v["focused"] == false));
    next(&mut state, &terminal);
    assert!(matches!(
        second.recv_timeout(WAIT).unwrap().action,
        PagePush::Focus(false)
    ));
    cli.send(json!({"op":"focus","instance":instance}));
    assert_eq!(terminal.webview_interactive(instance), Some(false));
    cli.send(json!({"op":"emit","handle":registered["handle"],"event":"changed","payload":7}));
    next(&mut state, &terminal);
    for (receiver, generation) in [(&replacement, 2), (&second, 1)] {
        let push = receiver.recv_timeout(WAIT).unwrap();
        assert_eq!(push.generation, generation);
        assert!(
            matches!(push.action,PagePush::Event{event,payload} if event=="changed" && payload==7)
        );
    }
    drop(cli);
    while state.panes[&1].sockets.has_registrations() {
        next(&mut state, &terminal);
    }
    assert!(matches!(
        second.recv_timeout(WAIT).unwrap().action,
        PagePush::Closed
    ));
    assert_eq!(
        terminal.webview_state(instance),
        laztty_core::WebviewState::Unregistered
    );
}
