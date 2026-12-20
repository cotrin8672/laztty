use crate::{
    session_client::{SessionClient, WindowUpdate},
    session_pipe::{Access, Scope, tests::window_test_pair},
    session_server::tests::{Harness, ORZMA_PROBE_ENV, fixture, ready_pid},
    session_wire::{PageAction, PagePush, PageRequest, Request},
};
use std::{
    thread,
    time::{Duration, Instant},
};

#[test]
fn local_and_ssh_windows_get_the_same_offline_pages_and_assets() {
    let name = "surface-wire";
    for scope in [Scope::Logon, Scope::SshShare] {
        let mut h = Harness::new();
        h.server.scope = scope;
        let mut view = None;
        let mut launch = fixture();
        launch.env.push((ORZMA_PROBE_ENV.into(), "1".into()));
        h.ok(
            &mut view,
            Request::Create {
                name: name.into(),
                launch,
            },
        );
        h.wait(&mut view, ready_pid);
        for access in [Access::Owner, Access::Guest] {
            if scope == Scope::Logon && access == Access::Guest {
                continue;
            }
            let server = &h.server;
            thread::scope(|threads| {
                let (mut pipe, client) = window_test_pair();
                threads.spawn(move || {
                    let _ = server.serve(&mut pipe, scope, access, std::process::id());
                });
                let local = (access == Access::Owner).then_some(scope);
                let (window, ready) = SessionClient::test_window_on_pipe(client, local, name);
                let deadline = Instant::now() + Duration::from_secs(5);
                let wait = || {
                    ready
                        .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                        .unwrap();
                };
                let snapshot = loop {
                    wait();
                    if let Some(update) = window.take_update() {
                        let WindowUpdate::Snapshot(snapshot) = update.unwrap() else {
                            panic!("{scope:?} {access:?} window ended");
                        };
                        if snapshot.surfaces.len() == 3 {
                            break snapshot;
                        }
                    }
                };
                let pane = snapshot.panes.into_iter().next().unwrap();
                let frame = pane.frame.into_frame().unwrap();
                let mut geometry = frame
                    .webviews
                    .iter()
                    .map(|placement| {
                        (
                            placement.col,
                            placement.row,
                            placement.cols,
                            placement.rows,
                            placement.zindex,
                        )
                    })
                    .collect::<Vec<_>>();
                geometry.sort_unstable();
                assert_eq!(
                    geometry,
                    [(3, 3, 4, 2, -1), (5, 15, 2, 1, -1), (10, 10, 6, 2, -1)]
                );
                for surface in snapshot.surfaces {
                    assert_eq!(surface.pane, pane.id);
                    let placement = frame
                        .webviews
                        .iter()
                        .find(|p| p.id == surface.instance)
                        .unwrap();
                    assert_eq!(
                        (surface.spec.size.cols, surface.spec.size.rows),
                        (placement.cols, placement.rows)
                    );
                    assert_eq!(
                        surface.spec.entry(),
                        format!("orzma://apc-{}/index.html", surface.instance)
                    );
                    let request = 9;
                    let generation = 7;
                    window
                        .webview(PageRequest {
                            pane: pane.id,
                            id: surface.id,
                            generation,
                            action: PageAction::Asset { request },
                        })
                        .unwrap();
                    let push = loop {
                        wait();
                        if let Some(push) = window.take_webview() {
                            break push;
                        }
                    };
                    assert_eq!(
                        (push.pane, push.id, push.generation),
                        (pane.id, surface.id, generation)
                    );
                    assert!(matches!(push.action,
                        PagePush::Asset { request: 9, status: 200, mime, bytes }
                        if mime.starts_with("text/html") && bytes == b"<p>OK</p>"
                    ));
                }
            });
        }
        h.ok(&mut view, Request::Close { name: name.into() });
    }
}

#[test]
fn guest_asset_requests_do_not_grant_other_host_commands() {
    use crate::{
        session_server::guest_can_request,
        session_wire::{Command, LinkPoint},
    };
    assert!(guest_can_request(&Request::Webview(PageRequest {
        pane: 1,
        id: 2,
        generation: 3,
        action: PageAction::Asset { request: 4 }
    })));
    assert!(!guest_can_request(&Request::Command {
        layout: Some(1),
        command: Command::PasteClipboard,
    }));
    assert!(!guest_can_request(&Request::PaneCommand {
        pane_id: 2,
        command: Command::PasteClipboard,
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
