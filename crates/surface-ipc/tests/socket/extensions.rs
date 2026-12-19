use super::*;
use laztty_surface::{LAZTTY_ORZMA_EXT_ENV, LAZTTY_ORZMA_EXT_SOCK_ENV};

fn register(fixture: &Fixture) -> (BufReader<UnixStream>, String) {
    let mut stream = fixture.connect();
    fixture.hello(&mut stream);
    fixture.register(&mut stream, true);
    let ServerEvent::Registered {
        ready,
        interactive: true,
        instance,
        ..
    } = fixture.next()
    else {
        panic!()
    };
    ready.complete(Ok(()));
    assert_eq!(receive(&mut stream)["instance"], instance);
    assert!(matches!(
        fixture.webview(),
        WebviewEvent::AssetRegistered { .. }
    ));
    (stream, instance)
}

#[test]
fn independent_results_keep_wire_ids_and_real_anchors() {
    let fixture = Fixture::new();
    assert_eq!(
        fixture.env(LAZTTY_ORZMA_EXT_ENV),
        "offset1,zindex1,viewport1,relative1,update1"
    );
    assert_eq!(
        fixture.env(LAZTTY_ORZMA_EXT_SOCK_ENV),
        fixture.env(ORZMA_SOCK_ENV)
    );
    assert_eq!(fixture.server.child_env().len(), 4);
    let (mut stream, instance) = register(&fixture);
    let parent = "a".repeat(32);
    send(
        &mut stream,
        json!({"op":"laztty.mount","reqId":"1","instance":instance,"rows":200,"cols":400,"viewport":{"row":8,"col":1},"offset":{"x":65535,"y":1},"zindex":1,"interactive":false}),
    );
    send(
        &mut stream,
        json!({"op":"laztty.update","reqId":"2","instance":instance,"zindex":-2,"interactive":true}),
    );
    send(
        &mut stream,
        json!({"op":"laztty.mount","reqId":"3","instance":instance,"rows":1,"cols":1,"relative_to":{"instance":parent,"row":-3,"col":-1}}),
    );
    send(&mut stream, json!({"op":"unmount","instance":instance}));
    let ServerEvent::Mount {
        ready: Some(first),
        size,
        layout,
        ..
    } = fixture.next()
    else {
        panic!()
    };
    assert_eq!(
        size,
        CellSize {
            rows: 200,
            cols: 400
        }
    );
    assert_eq!(
        layout,
        SurfaceMountLayout {
            anchoring: SurfaceAnchoring::Viewport { row: 8, col: 1 },
            offset: (65535, 1),
            zindex: 1,
            interactive: Some(false)
        }
    );
    let ServerEvent::Update {
        ready: second,
        update,
        ..
    } = fixture.next()
    else {
        panic!()
    };
    assert_eq!(
        update,
        SurfaceUpdateSpec {
            offset: None,
            zindex: Some(-2),
            interactive: Some(true)
        }
    );
    let ServerEvent::Mount {
        ready: Some(third),
        layout,
        ..
    } = fixture.next()
    else {
        panic!()
    };
    assert_eq!(
        layout,
        SurfaceMountLayout {
            anchoring: SurfaceAnchoring::RelativeTo {
                instance: parent,
                row: -3,
                col: -1
            },
            ..SurfaceMountLayout::at(0, 0)
        }
    );
    assert!(matches!(fixture.next(), ServerEvent::Unmount { .. }));
    second.accept().unwrap().complete(Ok(()));
    assert_eq!(
        receive(&mut stream),
        json!({"op":"laztty.update_result","instance":instance,"reqId":"2","ok":true})
    );
    first.accept().unwrap().complete(Ok(()));
    assert_eq!(
        receive(&mut stream),
        json!({"op":"laztty.mount_result","instance":instance,"reqId":"1","ok":true})
    );
    third
        .accept()
        .unwrap()
        .complete(Err("unknown_parent".into()));
    assert_eq!(
        receive(&mut stream),
        json!({"op":"laztty.mount_result","instance":instance,"reqId":"3","ok":false,"error":"unknown_parent"})
    );
}

#[test]
fn strict_errors_preserve_correlation_and_do_not_enqueue() {
    let fixture = Fixture::new();
    let (mut stream, instance) = register(&fixture);
    let mut other = fixture.connect();
    fixture.hello(&mut other);
    let base = json!({"op":"laztty.mount","instance":instance,"at":{"row":0,"col":0},"rows":1,"cols":1,"reqId":"r"});
    send(&mut other, base.clone());
    assert_eq!(receive(&mut other)["error"], "not_owner");
    for (patch, error) in [
        (json!({"instance":"A".repeat(32)}), "malformed_instance"),
        (json!({"instance":"f".repeat(32)}), "unknown_instance"),
        (json!({"rows":0}), "size_out_of_range"),
        (json!({"cols":401}), "size_out_of_range"),
        (json!({"future":true}), "invalid_request"),
        (json!({"at":{"row":1,"col":2,"x":3}}), "invalid_request"),
        (json!({"offset":{"x":3}}), "invalid_request"),
        (json!({"offset":{"x":0,"y":-1}}), "invalid_request"),
        (json!({"viewport":{"row":0,"col":0}}), "invalid_request"),
        (json!({"interactive":null}), "invalid_request"),
        (json!({"zindex":1.5}), "invalid_request"),
    ] {
        let mut message = base.clone();
        message
            .as_object_mut()
            .unwrap()
            .extend(patch.as_object().unwrap().clone());
        send(&mut stream, message.clone());
        assert_eq!(
            receive(&mut stream),
            json!({"op":"laztty.mount_result","instance":message["instance"],"reqId":"r","ok":false,"error":error})
        );
    }
    for patch in [
        json!({}),
        json!({"zindex":0,"at":{"row":0,"col":1}}),
        json!({"offset":null}),
        json!({"interactive":"false"}),
    ] {
        let mut message = json!({"op":"laztty.update","instance":instance,"reqId":"u"});
        message
            .as_object_mut()
            .unwrap()
            .extend(patch.as_object().unwrap().clone());
        send(&mut stream, message);
        assert_eq!(
            receive(&mut stream),
            json!({"op":"laztty.update_result","instance":instance,"reqId":"u","ok":false,"error":"invalid_request"})
        );
    }
    send(
        &mut stream,
        json!({"op":"laztty.update","instance":instance,"reqId":"a".repeat(129),"interactive":true}),
    );
    assert_eq!(receive(&mut stream)["error"], "invalid_request");
    fixture.assert_no_control_events();
}

#[test]
fn pending_limit_is_shared_and_reusable() {
    let fixture = Fixture::new();
    let (mut stream, instance) = register(&fixture);
    let mut pending = Vec::new();
    for i in 0..32 {
        send(
            &mut stream,
            json!({"op":"laztty.mount","instance":instance,"rows":1,"cols":1,"at":{"row":1,"col":4},"reqId":i.to_string()}),
        );
        let ServerEvent::Mount {
            layout,
            ready: Some(ready),
            ..
        } = fixture.next()
        else {
            panic!()
        };
        assert_eq!(layout, SurfaceMountLayout::at(1, 4));
        pending.push(ready);
    }
    let update = json!({"op":"laztty.update","instance":instance,"interactive":true});
    send(&mut stream, update.clone());
    assert_eq!(
        receive(&mut stream),
        json!({"op":"laztty.update_result","instance":instance,"ok":false,"error":"busy"})
    );
    fixture.assert_no_control_events();
    pending.pop().unwrap().accept().unwrap().complete(Ok(()));
    assert_eq!(receive(&mut stream)["reqId"], "31");
    send(&mut stream, update);
    let ServerEvent::Update { ready, .. } = fixture.next() else {
        panic!()
    };
    ready.accept().unwrap().complete(Err("not_mounted".into()));
    assert_eq!(receive(&mut stream)["error"], "not_mounted");
    drop(stream);
    assert!(matches!(fixture.next(), ServerEvent::Disconnected { .. }));
    for ready in pending {
        assert!(ready.accept().is_none());
    }
}

#[test]
fn pane_close_cancels_only_unaccepted_requests() {
    let mut fixture = Fixture::new();
    let (mut stream, instance) = register(&fixture);
    for id in ["a", "b"] {
        send(
            &mut stream,
            json!({"op":"laztty.update","instance":instance,"reqId":id,"offset":{"x":2,"y":1}}),
        );
    }
    let ServerEvent::Update { ready: first, .. } = fixture.next() else {
        panic!()
    };
    let ServerEvent::Update { ready: second, .. } = fixture.next() else {
        panic!()
    };
    let accepted = first.accept().unwrap();
    fixture.server.pane_closed();
    assert_eq!(
        receive(&mut stream),
        json!({"op":"laztty.update_result","instance":instance,"ok":false,"reqId":"b","error":"owner_gone"})
    );
    assert!(second.accept().is_none());
    accepted.complete(Ok(()));
    assert_eq!(receive(&mut stream)["reqId"], "a");
}

#[test]
fn upstream_call_expiration_releases_slots_and_rejects_late_replies() {
    let fixture = Fixture::new();
    let (mut stream, instance) = register(&fixture);
    let host = fixture.server.socket_host().unwrap();
    host.placement_mounted(&instance, 3, 4).unwrap();
    let WebviewEvent::Mounted { mount, .. } = fixture.webview() else {
        panic!()
    };
    let call = |id: String| {
        host.command(WebviewCommand::PageCall {
            mount,
            page_req: id,
            method: "load".into(),
            params: Value::Null,
        })
        .unwrap()
    };
    let mut late = Value::Null;
    for n in 0..32 {
        call(n.to_string());
        late = receive(&mut stream)["reqId"].clone();
    }
    call("overflow".into());
    assert!(
        matches!(fixture.webview(),WebviewEvent::PageReply{outcome:Err(error),..} if error=="overloaded")
    );
    for n in 0..32 {
        host.expire_call(mount, &n.to_string()).unwrap();
        assert!(
            matches!(fixture.webview(),WebviewEvent::PageReply{page_req,outcome:Err(error),..} if page_req==n.to_string() && error=="timeout")
        );
    }
    send(
        &mut stream,
        json!({"op":"reply","reqId":late,"ok":true,"value":"stale"}),
    );
    call("fresh".into());
    let fresh = receive(&mut stream);
    send(
        &mut stream,
        json!({"op":"reply","reqId":fresh["reqId"],"ok":true,"value":7}),
    );
    assert!(
        matches!(fixture.webview(),WebviewEvent::PageReply{page_req,outcome:Ok(value),..} if page_req=="fresh" && value==7)
    );
}
