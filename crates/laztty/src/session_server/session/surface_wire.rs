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
fn local_and_ssh_windows_get_the_same_offline_pages_and_assets() {
    let name = "surface-wire";
    for scope in [Scope::Logon, Scope::SshShare] {
        let mut h = Harness::new();
        h.server.scope = scope;
        let mut view = None;
        h.ok(
            &mut view,
            Request::Create {
                name: name.into(),
                launch: fixture(),
            },
        );
        h.wait(&mut view, ready_pid);
        {
            // Exercise the real Ghostty parser and session wire independently of which
            // ConPTY the libtest process actually loaded. Packaged ConPTY is checked
            // separately by the native desktop smoke.
            let session = h.server.get(name).unwrap();
            let guard = session.lock_live();
            let live = guard.as_ref().unwrap();
            let terminal = live.mux.terminal(live.last.pane).unwrap();
            terminal.test_write(
                concat!(
                    "\x1b[4;4H\x1b_Oa=T,i=41,p=2,c=4,r=2,C=1,q=2;PHA+b25lPC9wPg==\x1b\\",
                    "\x1b[11;11H\x1b_Oa=p,i=41,p=3,c=6,r=2,C=1,q=2\x1b\\",
                    "\x1b_Oa=T,i=42,p=7,c=2,r=1,U=1,q=2;PHA+dHdvPC9wPg==\x1b\\",
                    "\x1b[16;6H\x1b[38;5;42;58;5;7m\u{10eeef}\u{0305}\u{0305}\u{10eeef}\x1b[0m",
                    "\x1b[18;1H",
                )
                .as_bytes(),
            );
            let frame = terminal.snapshot();
            assert_eq!(frame.webviews.len(), 3, "{scope:?} fixture projection");
        }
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
                let (window, ready, reports_owner) =
                    SessionClient::test_window_on_pipe(client, local, name);
                assert_eq!(
                    reports_owner,
                    access == Access::Owner,
                    "{scope:?}/{access:?} Hello"
                );
                let wait = |deadline: Instant, phase: &str| {
                    ready
                        .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                        .unwrap_or_else(|error| panic!("{scope:?}/{access:?} {phase}: {error}"));
                };
                let deadline = Instant::now() + Duration::from_secs(5);
                let snapshot = loop {
                    if let Some(update) = window.take_update() {
                        let WindowUpdate::Snapshot(snapshot) = update.unwrap() else {
                            panic!("{scope:?}/{access:?} window ended");
                        };
                        assert_eq!(
                            snapshot.surfaces.len(),
                            3,
                            "{scope:?}/{access:?} placements"
                        );
                        break snapshot;
                    }
                    wait(deadline, "initial snapshot");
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
                for (index, surface) in snapshot.surfaces.into_iter().enumerate() {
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
                    let request = 9 + index as u64;
                    let generation = 7;
                    let expected: &[u8] = if placement.cols == 2 {
                        b"<p>two</p>"
                    } else {
                        b"<p>one</p>"
                    };
                    window
                        .webview(PageRequest {
                            pane: pane.id,
                            id: surface.id,
                            generation,
                            action: PageAction::Asset { request },
                        })
                        .unwrap();
                    let deadline = Instant::now() + Duration::from_secs(5);
                    let push = loop {
                        if let Some(push) = window.take_webview() {
                            break push;
                        }
                        wait(deadline, "asset reply");
                    };
                    assert_eq!(
                        (push.pane, push.id, push.generation),
                        (pane.id, surface.id, generation)
                    );
                    assert!(matches!(push.action,
                        PagePush::Asset { request: actual, status: 200, mime, bytes }
                        if actual == request && mime.starts_with("text/html") && bytes == expected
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
