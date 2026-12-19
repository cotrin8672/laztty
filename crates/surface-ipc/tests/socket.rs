#![cfg(windows)]

use laztty_surface::{
    CellRect, CellSize, Navigation, ORZMA_SOCK_ENV, ORZMA_TOKEN_ENV, ServerEvent, SurfaceAnchoring,
    SurfaceMountLayout, SurfaceServer, SurfaceUpdateSpec, WebviewAsset, WebviewCommand,
    WebviewEvent,
};
use serde_json::{Value, json};
use std::{
    fs,
    io::{self, BufRead, BufReader, Write},
    path::{Path, PathBuf},
    sync::mpsc,
    time::Duration,
};
use tempfile::TempDir;
use uds_windows::UnixStream;

const WAIT: Duration = Duration::from_secs(4);

struct Fixture {
    server: SurfaceServer,
    events: mpsc::Receiver<ServerEvent>,
    directory: TempDir,
    entry: &'static str,
}

impl Fixture {
    fn new() -> Self {
        let (sender, events) = mpsc::channel();
        let server = SurfaceServer::start(move |event| {
            let _ = sender.send(event);
        })
        .unwrap();
        let directory = tempfile::tempdir().unwrap();
        let entry = "入#力%.html";
        fs::write(directory.path().join(entry), "<!doctype html><p>Hello</p>").unwrap();
        Self {
            server,
            events,
            directory,
            entry,
        }
    }

    fn env(&self, name: &str) -> String {
        self.server
            .child_env()
            .into_iter()
            .find(|(key, _)| key == name)
            .unwrap()
            .1
    }

    fn path(&self) -> PathBuf {
        self.env(ORZMA_SOCK_ENV).into()
    }

    fn connect(&self) -> BufReader<UnixStream> {
        let stream = UnixStream::connect(self.path()).unwrap();
        stream.set_read_timeout(Some(WAIT)).unwrap();
        stream.set_write_timeout(Some(WAIT)).unwrap();
        BufReader::new(stream)
    }

    fn hello(&self, stream: &mut BufReader<UnixStream>) {
        send(
            stream,
            json!({"op":"hello","token":self.env(ORZMA_TOKEN_ENV)}),
        );
    }

    fn register(&self, stream: &mut BufReader<UnixStream>, interactive: bool) {
        send(
            stream,
            json!({
                "op":"register", "kind":"dir", "root":self.directory.path(),
                "entry":self.entry, "interactive":interactive,
            }),
        );
    }

    fn next(&self) -> ServerEvent {
        loop {
            let event = self.events.recv_timeout(WAIT).unwrap();
            if !matches!(
                event,
                ServerEvent::Webview(_) | ServerEvent::RemovePlacements { .. }
            ) {
                return event;
            }
        }
    }

    fn webview(&self) -> WebviewEvent<()> {
        let ServerEvent::Webview(event) = self.events.recv_timeout(WAIT).unwrap() else {
            panic!("expected an upstream WebView event");
        };
        event
    }

    fn assert_no_control_events(&self) {
        while let Ok(event) = self.events.try_recv() {
            assert!(matches!(event, ServerEvent::Webview(_)));
        }
    }
}

fn send(stream: &mut BufReader<UnixStream>, value: Value) {
    writeln!(stream.get_mut(), "{value}").unwrap();
}

fn receive(stream: &mut BufReader<UnixStream>) -> Value {
    let mut line = String::new();
    assert!(
        stream.read_line(&mut line).unwrap() > 0,
        "connection closed"
    );
    serde_json::from_str(&line).unwrap()
}

fn expect_closed(stream: &mut BufReader<UnixStream>) {
    let mut line = String::new();
    match stream.read_line(&mut line) {
        Ok(0) => (),
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::ConnectionReset | io::ErrorKind::ConnectionAborted
            ) => {}
        result => panic!("expected silent socket close, received {result:?}: {line:?}"),
    }
}

#[test]
fn registration_mount_unmount_and_remount_use_the_same_instance() {
    let fixture = Fixture::new();
    let mut stream = fixture.connect();
    fixture.hello(&mut stream);
    // The host ignores malformed and unknown requests and accepts additional fields.
    writeln!(stream.get_mut(), "bad json\r").unwrap();
    send(&mut stream, json!({"op":"future_request"}));
    fixture.register(&mut stream, false);
    let ServerEvent::Registered {
        owner,
        handle,
        instance,
        ready,
        ..
    } = fixture.next()
    else {
        panic!("expected registration");
    };
    assert_eq!(handle.len(), 26);
    assert_eq!(instance.len(), 32);
    ready.complete(Ok(()));
    assert_eq!(
        receive(&mut stream),
        json!({"ok":true,"handle":handle,"instance":instance})
    );
    assert!(
        matches!(fixture.webview(), WebviewEvent::AssetRegistered { handle: id, asset: WebviewAsset::Dir(root) }
        if id.as_str() == handle && root == fixture.directory.path().canonicalize().unwrap())
    );
    let host = fixture.server.socket_host().unwrap();

    let rect = CellRect {
        row: 3,
        col: 5,
        rows: 8,
        cols: 46,
    };
    for _ in 0..2 {
        send(
            &mut stream,
            json!({
                "op":"mount", "instance":instance, "row":rect.row, "col":rect.col,
                "rows":rect.rows, "cols":rect.cols, "future":null,
            }),
        );
        assert!(
            matches!(fixture.next(), ServerEvent::Mount { owner: id, instance: mounted, size, layout, ready: None }
            if id == owner && mounted == instance && size == (CellSize {rows:rect.rows,cols:rect.cols}) && layout==SurfaceMountLayout::at(rect.row,rect.col))
        );
        host.placement_mounted(&instance, rect.rows, rect.cols)
            .unwrap();
        let WebviewEvent::Mounted { mount, spec, .. } = fixture.webview() else {
            panic!("expected mount after terminal placement");
        };
        assert!(!spec.interactive());
        assert!(spec.url().ends_with("/%E5%85%A5%23%E5%8A%9B%25.html"));
        host.command(WebviewCommand::Composited { mount }).unwrap();
        assert_eq!(
            receive(&mut stream),
            json!({"op":"compositing","handle":handle,"instance":instance,"active":true})
        );

        send(&mut stream, json!({"op":"unmount","instance":instance}));
        assert!(
            matches!(fixture.next(), ServerEvent::Unmount { owner: id, instance: removed }
            if id == owner && removed == instance)
        );
        host.placement_unmounted(Some(&instance)).unwrap();
        assert_eq!(
            receive(&mut stream),
            json!({"op":"compositing","handle":handle,"instance":instance,"active":false})
        );
    }

    send(&mut stream, json!({"op":"unregister","handle":handle}));
    assert!(
        matches!(fixture.next(), ServerEvent::Unregister { owner: id, handle: removed } if id == owner && removed == handle)
    );
    drop(stream);
    assert!(matches!(fixture.next(), ServerEvent::Disconnected { owner: id } if id == owner));
}

#[test]
fn validates_pane_token_paths_and_instance_ownership() {
    let fixture = Fixture::new();
    let other_pane = Fixture::new();
    assert_ne!(fixture.path(), other_pane.path());
    assert_ne!(
        fixture.env(ORZMA_TOKEN_ENV),
        other_pane.env(ORZMA_TOKEN_ENV)
    );

    let mut wrong_pane = other_pane.connect();
    fixture.hello(&mut wrong_pane);
    expect_closed(&mut wrong_pane);
    assert!(other_pane.events.try_recv().is_err());

    let mut oversized = fixture.connect();
    oversized.get_mut().write_all(&[b' '; 4097]).unwrap();
    expect_closed(&mut oversized);

    let mut owner_stream = fixture.connect();
    fixture.hello(&mut owner_stream);
    send(
        &mut owner_stream,
        json!({"op":"register","kind":"dir","root":".","entry":"index.html"}),
    );
    assert_eq!(receive(&mut owner_stream)["error"], "invalid_root");
    send(
        &mut owner_stream,
        json!({
            "op":"register","kind":"dir","root":fixture.directory.path(),"entry":"..\\index.html",
        }),
    );
    assert_eq!(receive(&mut owner_stream)["error"], "unsafe_entry");
    assert!(fixture.events.try_recv().is_err());

    fixture.register(&mut owner_stream, true);
    let ServerEvent::Registered {
        owner,
        handle,
        instance,
        ready,
        ..
    } = fixture.next()
    else {
        panic!("expected registration");
    };
    ready.complete(Ok(()));
    assert_eq!(receive(&mut owner_stream)["ok"], true);

    let mut other_connection = fixture.connect();
    fixture.hello(&mut other_connection);
    send(
        &mut other_connection,
        json!({"op":"mount","instance":instance,"row":0,"col":0,"rows":3,"cols":5}),
    );
    send(
        &mut other_connection,
        json!({"op":"unmount","instance":instance}),
    );
    send(
        &mut other_connection,
        json!({"op":"unregister","handle":handle}),
    );
    send(
        &mut other_connection,
        json!({"op":"new_instance","handle":handle}),
    );
    assert_eq!(receive(&mut other_connection)["error"], "not_owner");

    send(
        &mut owner_stream,
        json!({"op":"mount","instance":instance,"row":0,"col":0,"rows":201,"cols":5}),
    );
    send(
        &mut owner_stream,
        json!({"op":"mount","instance":instance,"row":0,"col":0,"rows":5,"cols":0}),
    );
    send(
        &mut owner_stream,
        json!({"op":"new_instance","handle":handle}),
    );
    let ServerEvent::NewInstance {
        owner: id,
        handle: new_handle,
        instance: second,
        ready,
    } = fixture.next()
    else {
        panic!("only a new instance should reach the host");
    };
    assert_eq!(id, owner);
    assert_eq!(new_handle, handle);
    assert_ne!(second, instance);
    ready.complete(Ok(()));
    assert_eq!(
        receive(&mut owner_stream),
        json!({"ok":true,"instance":second})
    );
    fixture.assert_no_control_events();

    drop(owner_stream);
    assert!(matches!(fixture.next(), ServerEvent::Disconnected { owner: id } if id == owner));
}

#[test]
fn pipelined_registrations_and_new_instances_release_by_handle_and_connection() {
    let fixture = Fixture::new();
    let mut owner_stream = fixture.connect();
    let mut other_stream = fixture.connect();
    fixture.hello(&mut owner_stream);
    fixture.hello(&mut other_stream);
    fixture.register(&mut owner_stream, true);
    fixture.register(&mut owner_stream, false);

    let mut registrations = Vec::new();
    for _ in 0..2 {
        let ServerEvent::Registered {
            owner,
            handle,
            instance,
            ready,
            ..
        } = fixture.next()
        else {
            panic!("expected ordered registration");
        };
        ready.complete(Ok(()));
        assert_eq!(
            receive(&mut owner_stream),
            json!({"ok":true,"handle":handle,"instance":instance})
        );
        registrations.push((owner, handle, instance));
    }
    let [
        (owner, first, first_instance),
        (same_owner, second, second_instance),
    ] = registrations.as_slice()
    else {
        unreachable!();
    };
    assert_eq!(owner, same_owner);
    assert_ne!(first, second);
    assert_ne!(first_instance, second_instance);

    fixture.register(&mut other_stream, true);
    let ServerEvent::Registered {
        owner: peer,
        handle: peer_handle,
        ready,
        ..
    } = fixture.next()
    else {
        panic!("expected peer registration");
    };
    assert_ne!(peer, *owner);
    ready.complete(Ok(()));
    assert_eq!(receive(&mut other_stream)["handle"], peer_handle);

    send(
        &mut owner_stream,
        json!({"op":"new_instance","handle":first}),
    );
    let ServerEvent::NewInstance {
        instance: extra,
        ready,
        ..
    } = fixture.next()
    else {
        panic!("expected second instance on first handle");
    };
    ready.complete(Ok(()));
    assert_eq!(receive(&mut owner_stream)["instance"], extra);

    send(&mut owner_stream, json!({"op":"unregister","handle":first}));
    assert!(matches!(fixture.next(), ServerEvent::Unregister { handle, .. } if &handle == first));
    for instance in [first_instance, &extra] {
        send(
            &mut owner_stream,
            json!(
                {"op":"mount","instance":instance,"row":0,"col":0,"rows":5,"cols":5}
            ),
        );
    }
    send(
        &mut owner_stream,
        json!({"op":"new_instance","handle":first}),
    );
    assert_eq!(receive(&mut owner_stream)["error"], "unknown_handle");
    fixture.assert_no_control_events();

    send(
        &mut owner_stream,
        json!({
            "op":"mount","instance":second_instance,"row":0,"col":0,"rows":5,"cols":5
        }),
    );
    assert!(
        matches!(fixture.next(), ServerEvent::Mount { instance, .. } if &instance == second_instance)
    );
    drop(owner_stream);
    assert!(matches!(fixture.next(), ServerEvent::Disconnected { owner: id } if id == *owner));

    send(
        &mut other_stream,
        json!({"op":"new_instance","handle":second}),
    );
    assert_eq!(receive(&mut other_stream)["error"], "unknown_handle");
    send(
        &mut other_stream,
        json!({"op":"new_instance","handle":peer_handle}),
    );
    let ServerEvent::NewInstance {
        owner,
        instance,
        ready,
        ..
    } = fixture.next()
    else {
        panic!("peer registration must survive");
    };
    assert_eq!(owner, peer);
    ready.complete(Ok(()));
    assert_eq!(receive(&mut other_stream)["instance"], instance);
}

#[test]
fn disconnect_cancels_a_pending_registration_and_server_drop_removes_the_socket() {
    let fixture = Fixture::new();
    let path = fixture.path();
    assert!(Path::new(&path).is_absolute());

    let mut stream = fixture.connect();
    fixture.hello(&mut stream);
    fixture.register(&mut stream, true);
    fixture.register(&mut stream, true);
    let ServerEvent::Registered { owner, ready, .. } = fixture.next() else {
        panic!("expected registration");
    };
    drop(stream);
    assert!(matches!(fixture.next(), ServerEvent::Disconnected { owner: id } if id == owner));
    ready.complete(Ok(()));

    let mut active = fixture.connect();
    fixture.hello(&mut active);
    fixture.register(&mut active, true);
    let ServerEvent::Registered { ready, .. } = fixture.next() else {
        panic!("expected registration");
    };
    ready.complete(Ok(()));
    assert_eq!(receive(&mut active)["ok"], true);
    drop(fixture);
    expect_closed(&mut active);
    assert!(!path.try_exists().unwrap());
    assert!(!path.parent().unwrap().try_exists().unwrap());
}

#[test]
fn closed_pane_releases_registrations_while_the_peer_keeps_its_connection() {
    let mut fixture = Fixture::new();
    let mut stream = fixture.connect();
    fixture.hello(&mut stream);
    fixture.register(&mut stream, true);
    let ServerEvent::Registered {
        owner,
        handle,
        ready,
        ..
    } = fixture.next()
    else {
        panic!("expected registration");
    };
    ready.complete(Ok(()));
    assert_eq!(receive(&mut stream)["ok"], true);

    fixture.register(&mut stream, true);
    let ServerEvent::Registered { ready: pending, .. } = fixture.next() else {
        panic!("expected another pending registration");
    };
    fixture.server.pane_closed();
    assert_eq!(receive(&mut stream)["error"], "owner_gone");
    assert!(pending.is_closed());
    fixture.register(&mut stream, true);
    assert_eq!(receive(&mut stream)["error"], "owner_gone");
    send(&mut stream, json!({"op":"new_instance","handle":handle}));
    assert_eq!(receive(&mut stream)["error"], "unknown_handle");
    fixture.assert_no_control_events();

    drop(stream);
    assert!(matches!(fixture.next(), ServerEvent::Disconnected { owner: id } if id == owner));
}

#[test]
fn inline_mounts_route_page_calls_events_focus_and_navigation_through_orzma() {
    let fixture = Fixture::new();
    let host = fixture.server.socket_host().unwrap();
    host.set_visible(true).unwrap();
    host.set_active(true).unwrap();
    let mut stream = fixture.connect();
    fixture.hello(&mut stream);
    send(
        &mut stream,
        json!({
            "op":"register", "kind":"inline", "html":"<!doctype html><p>hi</p>",
            "preload":["window.loaded = true"], "forward_keys":[{"mods":["ctrl"],"key":"b"}],
        }),
    );
    let ServerEvent::Registered {
        owner,
        handle,
        instance,
        directory: None,
        interactive: true,
        ready,
    } = fixture.next()
    else {
        panic!("expected inline registration");
    };
    ready.complete(Ok(()));
    assert_eq!(
        receive(&mut stream),
        json!({"ok":true,"handle":handle,"instance":instance})
    );
    assert!(
        matches!(fixture.webview(), WebviewEvent::AssetRegistered { asset: WebviewAsset::Inline(html), .. }
        if html == b"<!doctype html><p>hi</p>")
    );
    send(
        &mut stream,
        json!({"op":"mount","instance":instance,"row":0,"col":0,"rows":5,"cols":5}),
    );
    assert!(matches!(fixture.next(), ServerEvent::Mount { owner: id, .. } if id == owner));
    host.placement_mounted(&instance, 5, 5).unwrap();
    let WebviewEvent::Mounted { mount, spec, .. } = fixture.webview() else {
        panic!("expected inline mount");
    };
    assert_eq!(spec.url(), format!("orzma://{handle}/index.html"));
    assert!(spec.bridged());
    assert_eq!(spec.preload(), ["window.loaded = true"]);
    assert_eq!(spec.forward_keys()[0].key(), "b");

    send(&mut stream, json!({"op":"focus","instance":instance}));
    assert_eq!(
        receive(&mut stream),
        json!({"op":"focus_changed","handle":handle,"instance":instance,"focused":true})
    );
    assert!(
        matches!(fixture.webview(), WebviewEvent::FocusChanged { focused: Some(id) } if id == mount)
    );
    send(&mut stream, json!({"op":"focus","instance":null}));
    assert_eq!(receive(&mut stream)["focused"], false);
    assert!(matches!(
        fixture.webview(),
        WebviewEvent::FocusChanged { focused: None }
    ));

    host.command(WebviewCommand::Focus { mount: Some(mount) })
        .unwrap();
    host.command(WebviewCommand::Focus { mount: None }).unwrap();
    assert!(receive(&mut stream)["focused"].as_bool().unwrap());
    assert!(!receive(&mut stream)["focused"].as_bool().unwrap());
    assert!(matches!(
        fixture.webview(),
        WebviewEvent::FocusChanged { focused: Some(id) } if id == mount
    ));
    assert!(!host.focus_matches(Some(mount)));
    assert!(matches!(
        fixture.webview(),
        WebviewEvent::FocusChanged { focused: None }
    ));
    assert!(host.focus_matches(None));

    host.set_interactive(&instance, false).unwrap();
    host.command(WebviewCommand::Focus { mount: Some(mount) })
        .unwrap();
    send(&mut stream, json!({"op":"focus","instance":instance}));
    // The next command serves as an ordering barrier. Neither focus path
    // should produce a focus event before it.

    send(
        &mut stream,
        json!({"op":"set_forward_keys","handle":handle,"keys":[{"mods":[],"key":"f2"}]}),
    );
    assert!(
        matches!(fixture.webview(), WebviewEvent::ForwardKeysChanged { handle: id, keys }
        if id.as_str() == handle && keys[0].key() == "f2")
    );
    send(
        &mut stream,
        json!({"op":"navigate","instance":instance,"action":"reload"}),
    );
    assert!(
        matches!(fixture.webview(), WebviewEvent::Navigate { mount: id, navigation: Navigation::Reload } if id == mount)
    );

    host.set_interactive(&instance, true).unwrap();
    send(&mut stream, json!({"op":"focus","instance":instance}));
    assert_eq!(receive(&mut stream)["focused"], true);
    assert!(matches!(fixture.webview(),WebviewEvent::FocusChanged{focused:Some(id)} if id==mount));
    host.set_interactive(&instance, false).unwrap();
    assert_eq!(receive(&mut stream)["focused"], false);
    assert!(matches!(
        fixture.webview(),
        WebviewEvent::FocusChanged { focused: None }
    ));

    host.command(WebviewCommand::PageEmit {
        mount,
        event: "page".into(),
        payload: json!(17),
    })
    .unwrap();
    assert_eq!(
        receive(&mut stream),
        json!({"op":"event","handle":handle,"event":"page","payload":17})
    );
    send(
        &mut stream,
        json!({"op":"emit","handle":handle,"event":"program","payload":{"ok":true}}),
    );
    assert!(
        matches!(fixture.webview(), WebviewEvent::PageEvent { mount: id, event, payload }
        if id == mount && event == "program" && payload == json!({"ok":true}))
    );

    host.command(WebviewCommand::PageCall {
        mount,
        page_req: "page-id".into(),
        method: "save".into(),
        params: json!("こんにちは"),
    })
    .unwrap();
    let call = receive(&mut stream);
    let req_id = call["reqId"].as_str().unwrap();
    assert_eq!(
        call,
        json!({"op":"call","handle":handle,"instance":instance,"reqId":req_id,"method":"save","params":"こんにちは"})
    );
    let mut other = fixture.connect();
    fixture.hello(&mut other);
    send(
        &mut other,
        json!({"op":"reply","reqId":req_id,"ok":true,"value":"wrong connection"}),
    );
    send(&mut other, json!({"op":"new_instance","handle":handle}));
    assert_eq!(receive(&mut other)["error"], "not_owner");
    assert!(fixture.events.try_recv().is_err());
    send(
        &mut stream,
        json!({"op":"reply","reqId":req_id,"ok":true,"value":{"saved":true}}),
    );
    assert!(
        matches!(fixture.webview(), WebviewEvent::PageReply { mount: id, page_req, outcome: Ok(value) }
        if id == mount && page_req == "page-id" && value == json!({"saved":true}))
    );

    host.command(WebviewCommand::PageCall {
        mount,
        page_req: "abandoned".into(),
        method: "wait".into(),
        params: Value::Null,
    })
    .unwrap();
    assert_eq!(receive(&mut stream)["op"], "call");
    drop(stream);
    assert!(
        matches!(fixture.webview(), WebviewEvent::PageReply { mount: id, page_req, outcome: Err(error) }
        if id == mount && page_req == "abandoned" && error == "owner_disconnected")
    );
}

#[test]
fn url_registration_uses_the_upstream_scheme_and_bridge_rules() {
    let fixture = Fixture::new();
    let host = fixture.server.socket_host().unwrap();
    let mut stream = fixture.connect();
    fixture.hello(&mut stream);
    send(
        &mut stream,
        json!({"op":"register","kind":"url","url":"file:///c:/foo.html"}),
    );
    assert_eq!(receive(&mut stream)["error"], "unsupported_scheme");
    send(
        &mut stream,
        json!({"op":"register","kind":"url","url":"https://EXAMPLE.com/a"}),
    );
    let ServerEvent::Registered {
        instance, ready, ..
    } = fixture.next()
    else {
        panic!("expected remote registration");
    };
    ready.complete(Ok(()));
    assert_eq!(receive(&mut stream)["ok"], true);
    send(
        &mut stream,
        json!({"op":"mount","instance":instance,"row":0,"col":0,"rows":5,"cols":5}),
    );
    assert!(matches!(fixture.next(), ServerEvent::Mount { .. }));
    host.placement_mounted(&instance, 5, 5).unwrap();
    let WebviewEvent::Mounted { mount, spec, .. } = fixture.webview() else {
        panic!("expected remote mount");
    };
    assert_eq!(spec.url(), "https://example.com/a");
    assert!(!spec.bridged());
    send(
        &mut stream,
        json!({"op":"navigate","instance":instance,"action":{"to":"https://example.com/b"}}),
    );
    assert!(
        matches!(fixture.webview(), WebviewEvent::Navigate { mount: id, navigation: Navigation::To(url) }
        if id == mount && url == "https://example.com/b")
    );
    host.command(WebviewCommand::PageCall {
        mount,
        page_req: "no-bridge".into(),
        method: "query".into(),
        params: Value::Null,
    })
    .unwrap();
    assert!(
        matches!(fixture.webview(), WebviewEvent::PageReply { mount: id, page_req, outcome: Err(error) }
        if id == mount && page_req == "no-bridge" && error == "no_owner")
    );
}

#[test]
fn directory_entry_can_be_created_after_registration_and_use_a_non_html_extension() {
    let fixture = Fixture::new();
    let mut stream = fixture.connect();
    fixture.hello(&mut stream);
    send(
        &mut stream,
        json!({
            "op": "register", "kind": "dir", "root": fixture.directory.path(), "entry": "later.svg",
        }),
    );
    let ServerEvent::Registered {
        instance,
        directory: Some(directory),
        ready,
        ..
    } = fixture.next()
    else {
        panic!("expected directory registration with an open root");
    };
    assert!(!directory.exists("later.svg"));
    ready.complete(Ok(()));
    assert_eq!(receive(&mut stream)["ok"], true);
    fs::write(fixture.directory.path().join("later.svg"), "<svg></svg>").unwrap();
    assert_eq!(directory.read("later.svg").unwrap(), b"<svg></svg>");
    assert!(matches!(
        fixture.webview(),
        WebviewEvent::AssetRegistered { .. }
    ));
    send(
        &mut stream,
        json!({"op":"mount", "instance":instance, "row":0, "col":0, "rows":3, "cols":5}),
    );
    assert!(matches!(fixture.next(), ServerEvent::Mount { .. }));
    fixture
        .server
        .socket_host()
        .unwrap()
        .placement_mounted(&instance, 3, 5)
        .unwrap();
    let WebviewEvent::Mounted { spec, .. } = fixture.webview() else {
        panic!("expected mounted SVG");
    };
    assert!(spec.url().ends_with("/later.svg"));
}

#[path = "socket/extensions.rs"]
mod extensions;
