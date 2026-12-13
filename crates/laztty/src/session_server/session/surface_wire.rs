use crate::{
    session_client::{SessionClient, WindowUpdate},
    session_pipe::{Access, Scope, tests::window_test_pair},
    session_server::tests::{Harness, fixture, ready_pid},
    session_wire::Request,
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
            let receive = || {
                // Notifications may be coalesced into the latest snapshot.
                let deadline = Instant::now() + Duration::from_secs(5);
                let update = loop {
                    ready
                        .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                        .unwrap();
                    if let Some(update) = window.take_update() {
                        break update.unwrap();
                    }
                };
                let WindowUpdate::Snapshot(snapshot) = update else {
                    panic!("{access:?} window ended");
                };
                snapshot
            };
            if access == Access::Guest {
                let snapshot = receive();
                assert!(snapshot.surfaces.is_empty());
                let frame = snapshot
                    .panes
                    .into_iter()
                    .next()
                    .unwrap()
                    .frame
                    .into_frame()
                    .unwrap();
                assert!(frame.webviews.is_empty());
                window.enable_webviews().unwrap();
            }
            let visible = || {
                let snapshot = receive();
                let [surface] = snapshot.surfaces.as_slice() else {
                    panic!("expected one WebView for {access:?}");
                };
                let pane = snapshot.panes.into_iter().next().unwrap();
                assert_eq!(pane.id, surface.pane);
                let frame = pane.frame.into_frame().unwrap();
                assert_eq!(frame.webviews.len(), 1);
                assert_eq!(frame.webviews[0].id, surface.instance);
                assert_eq!(surface.spec.url(), "orzma://wire-test/index.html");
                (snapshot.revision, surface.id)
            };
            let (first, page) = visible();
            session.lock_live().as_mut().unwrap().changed();
            let (second, same_page) = visible();
            assert_ne!(first, second);
            assert_eq!(page, same_page);
        });
    }
    h.ok(&mut view, Request::Close { name: name.into() });
}
