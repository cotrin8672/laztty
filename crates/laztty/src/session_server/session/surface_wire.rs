use crate::{
    session_client::{SessionClient, WindowUpdate},
    session_pipe::{Access, Scope, tests::window_test_pair},
    session_server::tests::{Harness, fixture, ready_pid},
    session_wire::Request,
    surface_host::Frame,
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use std::{
    thread,
    time::{Duration, Instant},
};

#[test]
fn owner_reuses_and_guest_receives_the_same_webview_pixels_across_polls() {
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
    let mut bytes = Vec::new();
    let mut encoder = png::Encoder::new(&mut bytes, 1, 1);
    encoder.set_color(png::ColorType::Rgba);
    encoder
        .write_header()
        .unwrap()
        .write_image_data(&[10, 20, 30, 255])
        .unwrap();
    let png = STANDARD.encode(bytes);
    {
        // Substitute only the WebView2 capture. Both windows use the real
        // placement, handshake, binary stream, poll acknowledgements and cache.
        let mut guard = session.lock_live();
        let live = guard.as_mut().unwrap();
        let pane = live.last.pane;
        live.launch.surfaces.mount_test_frame(
            pane,
            live.mux.terminal(pane).unwrap(),
            Frame {
                width: 1,
                height: 1,
                png: png.clone(),
                ..Frame::default()
            },
        );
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
                let [surface] = snapshot.surfaces.as_slice() else {
                    panic!("expected one WebView for {access:?}");
                };
                assert_eq!(surface.frame.png, png, "{access:?}");
                (snapshot.revision, surface.reuse_png)
            };
            let (first, reused) = receive();
            // The owner may have consumed an earlier full frame on the
            // reader thread before the UI picks up its first snapshot.
            if access == Access::Guest {
                assert!(!reused);
            }
            session.lock_live().as_mut().unwrap().changed();
            let (second, reused) = receive();
            assert_ne!(first, second);
            assert_eq!(reused, access == Access::Owner, "{access:?}");
        });
    }
    h.ok(&mut view, Request::Close { name: name.into() });
}
