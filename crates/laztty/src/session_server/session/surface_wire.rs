use crate::{
    session_client::{SessionClient, WindowUpdate},
    session_pipe::{Access, Scope, tests::window_test_pair},
    session_server::tests::{Harness, fixture, ready_pid},
    session_wire::{PageAction, PagePush, PageRequest, Request},
};
use std::{
    thread,
    time::{Duration, Instant},
};

#[test]
fn owner_receives_placement_and_guest_must_opt_in_before_it_is_delivered() {
    let mut h = Harness::new();
    h.server.scope = Scope::SshShare;
    let name = "surface-wire";
    let mut view = None;
    h.ok(
        &mut view,
        Request::Create {
            name: name.into(),
            launch: fixture(),
        },
    );
    h.wait(&mut view, ready_pid);
    let session = h.server.get(name).unwrap();
    {
        // Only the registration is synthetic. Use real windows, the binary
        // session wire and the same placement subscription as the GUI.
        let mut guard = session.lock_live();
        let live = guard.as_mut().unwrap();
        let pane = live.last.pane;
        live.launch
            .surfaces
            .mount_test_page(pane, live.mux.terminal(pane).unwrap());
    }
    for access in [Access::Owner, Access::Guest] {
        let server = &h.server;
        thread::scope(|scope| {
            let (mut pipe, client) = window_test_pair();
            scope.spawn(move || {
                let _ = server.serve(&mut pipe, Scope::SshShare, access, std::process::id());
            });
            let local = (access == Access::Owner).then_some(Scope::SshShare);
            let (window, ready) = SessionClient::test_window_on_pipe(client, local, name);
            let receive = |wait_for_consent: bool| {
                // Notifications may be coalesced into the latest snapshot.
                let deadline = Instant::now() + Duration::from_secs(5);
                loop {
                    ready
                        .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                        .unwrap();
                    let Some(update) = window.take_update() else {
                        continue;
                    };
                    let WindowUpdate::Snapshot(snapshot) = update.unwrap() else {
                        panic!("{access:?} window ended");
                    };
                    // PTY output can leave a pre-consent frame in flight.
                    if !wait_for_consent || !snapshot.surfaces.is_empty() {
                        break snapshot;
                    }
                }
            };
            let request_asset = |pane, id| {
                window
                    .webview(PageRequest {
                        pane,
                        id,
                        generation: 7,
                        action: PageAction::Asset {
                            request: 9,
                            url: "orzma://wire-test/index.html".into(),
                        },
                    })
                    .unwrap();
            };
            if access == Access::Guest {
                let snapshot = receive(false);
                assert!(snapshot.surfaces.is_empty());
                assert!(snapshot.legacy_webview_offer);
                let frame = snapshot
                    .panes
                    .into_iter()
                    .next()
                    .unwrap()
                    .frame
                    .into_frame()
                    .unwrap();
                assert!(frame.webviews.is_empty());
                // Before consent a request must be refused before looking up
                // any pane, even if the sender supplies a plausible page ID.
                request_asset(snapshot.active, 1);
                let deadline = Instant::now() + Duration::from_secs(5);
                loop {
                    ready
                        .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                        .unwrap();
                    assert!(window.take_webview().is_none());
                    if let Some(reason) = window.take_notice() {
                        assert!(reason.contains("WebView delivery disabled"), "{reason}");
                        break;
                    }
                }
                window.enable_webviews().unwrap();
            }
            let visible = |wait_for_consent| {
                let snapshot = receive(wait_for_consent);
                assert!(!snapshot.legacy_webview_offer);
                let [surface] = snapshot.surfaces.as_slice() else {
                    panic!("expected one WebView for {access:?}");
                };
                let pane = snapshot.panes.into_iter().next().unwrap();
                assert_eq!(pane.id, surface.pane);
                let frame = pane.frame.into_frame().unwrap();
                assert_eq!(frame.webviews.len(), 1);
                assert_eq!(frame.webviews[0].id, surface.instance);
                assert_eq!(surface.spec.url(), "orzma://wire-test/index.html");
                (snapshot.revision, surface.id, pane.id)
            };
            let (first, page, pane) = visible(access == Access::Guest);
            // The fixture has no asset source. A 404 still exercises the
            // page route and push stream independently of snapshot delivery.
            request_asset(pane, page);
            let deadline = Instant::now() + Duration::from_secs(5);
            let push = loop {
                ready
                    .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                    .unwrap();
                if let Some(push) = window.take_webview() {
                    break push;
                }
            };
            assert_eq!((push.pane, push.id, push.generation), (pane, page, 7));
            assert!(matches!(
                push.action,
                PagePush::Asset {
                    request: 9,
                    status: 404,
                    ..
                }
            ));
            session.lock_live().as_mut().unwrap().changed();
            let (second, same_page, _) = visible(false);
            assert_ne!(first, second);
            assert_eq!(page, same_page);
        });
    }
    h.ok(&mut view, Request::Close { name: name.into() });
}
