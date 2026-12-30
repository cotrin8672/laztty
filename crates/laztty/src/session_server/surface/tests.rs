use super::*;
use crate::session_wire::{PageAction, PagePush};
use std::{sync::mpsc, time::Duration};

const WAIT: Duration = Duration::from_secs(5);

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
    let request = |pane, generation, action| PageRequest {
        pane,
        id: surface.id,
        generation,
        action,
    };
    let asset = |request| PageAction::Asset { request };
    let url = surface.spec.entry();
    assert_eq!(url, format!("orzma://apc-{INSTANCE}/index.html"));
    assert!(!view.request(&subscriber, &request(PANE + 1, 4, asset(1)), lookup));
    assert!(view.request(&subscriber, &request(PANE, 4, asset(2)), lookup));
    let push = rx.recv_timeout(WAIT).unwrap();
    assert_eq!((push.pane, push.id, push.generation), (PANE, surface.id, 4));
    assert!(
        matches!(push.action, PagePush::Asset { request: 2, status: 200, bytes, .. }
        if bytes == HTML.as_bytes())
    );
    assert!(view.request(&subscriber, &request(PANE, 4, PageAction::Closed), lookup));
    assert!(view.request(&subscriber, &request(PANE, 4, asset(4)), lookup));
    view.begin_snapshot(|pane, instance| lookup(pane, instance).is_some());
    assert!(
        view.request(&subscriber, &request(PANE, 5, asset(5)), |_, _| {
            panic!("an invisible page must not look up its asset")
        })
    );
    assert!(matches!(rx.try_recv(), Err(mpsc::TryRecvError::Empty)));
    assert!(view.project(PANE, &placement, &document, &mut frame));
    assert_eq!(frame.pop().unwrap().id, surface.id);
    assert!(view.request(&subscriber, &request(PANE, 5, asset(6)), lookup));
    assert_eq!(rx.recv_timeout(WAIT).unwrap().generation, 5);

    view.retire_hidden(&[PANE], |_, _| panic!("visible document"));
    view.begin_snapshot(|_, _| true);
    view.retire_hidden(&[PANE + 1], |_, _| panic!("unrelated pane"));
    view.retire_hidden(&[PANE], |pane, instance| lookup(pane, instance).is_some());
    assert!(matches!(rx.try_recv(), Err(mpsc::TryRecvError::Empty)));
    view.retire_hidden(&[PANE], |_, _| false);
    let closed = rx.recv_timeout(WAIT).unwrap();
    assert_eq!(
        (closed.pane, closed.id, closed.generation),
        (PANE, surface.id, 5)
    );
    assert!(matches!(closed.action, PagePush::Closed));
    assert!(!view.request(&subscriber, &request(PANE, 6, asset(7)), |_, _| None));
}

#[test]
fn pane_removal_is_local_and_keeps_the_retained_svg_route() {
    const INSTANCE: &str = "00000000000000010000000000000002";
    let svg = "<svg xmlns='http://www.w3.org/2000/svg'></svg>";
    let document = Arc::new(laztty_core::ApcDocument::new(svg.into(), true).unwrap());
    let placement = laztty_core::WebviewPlacement {
        id: INSTANCE.into(),
        cols: 3,
        rows: 2,
        zindex: -17,
        ..Default::default()
    };
    let mut view = apc::View::default();
    let mut projected = Vec::new();
    for pane in [1, 2] {
        assert!(view.project(pane, &placement, &document, &mut projected));
    }
    let [first, second] = projected.as_slice() else {
        panic!("two placements expected")
    };
    assert_ne!(first.id, second.id);
    assert!((first.id & (1 << 63)) != 0 && (second.id & (1 << 63)) != 0);
    for surface in &projected {
        assert_eq!(
            surface.spec.entry(),
            format!("orzma://apc-{INSTANCE}/index.svg")
        );
    }
    let (tx, rx) = mpsc::channel();
    let subscriber = Arc::new(Connection::new(Arc::new(move |push, _| {
        tx.send(push).is_ok()
    })));
    let request = |pane, id| PageRequest {
        pane,
        id,
        generation: 1,
        action: PageAction::Asset { request: 99 },
    };

    // A matching ID alone or pane alone must not identify a route.
    assert!(
        !view.request(&subscriber, &request(2, first.id), |_, _| panic!(
            "wrong pane"
        ))
    );
    assert!(
        !view.request(&subscriber, &request(1, second.id), |_, _| panic!(
            "wrong ID"
        ))
    );
    assert!(view.request(&subscriber, &request(1, first.id), |_, _| None));
    assert!(matches!(rx.try_recv(), Err(mpsc::TryRecvError::Empty)));

    view.remove_pane(1);
    assert!(
        !view.request(&subscriber, &request(1, first.id), |_, _| panic!(
            "removed route"
        ))
    );
    assert!(
        view.request(&subscriber, &request(2, second.id), |pane, instance| {
            assert_eq!((pane, instance), (2, INSTANCE));
            Some(document.clone())
        })
    );
    let push = rx.recv_timeout(WAIT).unwrap();
    assert_eq!((push.pane, push.id, push.generation), (2, second.id, 1));
    assert!(
        matches!(push.action, PagePush::Asset { request: 99, status: 200, mime, bytes }
        if mime == "image/svg+xml; charset=utf-8" && bytes == svg.as_bytes())
    );
}
