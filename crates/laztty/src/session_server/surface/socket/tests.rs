use super::*;
use crate::session_server::{SessionKey, Wake};
use laztty_core::WebviewState;
use laztty_surface::{CellSize, SurfaceAnchoring, SurfaceMountLayout, SurfaceUpdateSpec};

impl crate::session_server::surface::Surfaces {
    pub(in crate::session_server) fn mount_test_page(
        &mut self,
        pane: PaneId,
        terminal: &TerminalSession,
    ) {
        let instance = "abcd".repeat(8);
        let handle = "wire-test";
        let sockets = &mut self.panes.get_mut(&pane).unwrap().sockets;
        sockets
            .register(terminal, handle.into(), instance.clone())
            .unwrap();
        sockets.registrations.insert(
            handle.into(),
            Registration {
                owner: 1,
                interactive: true,
                asset: None,
            },
        );
        terminal.mount_webview(&instance, 0, 0, 1, 1).unwrap();
        let spec = MountSpec::new(
            handle.into(),
            "orzma://wire-test/index.html",
            laztty_surface::PlacementSize { rows: 1, cols: 1 },
        )
        .with_interactive(true);
        sockets.mount(terminal, instance, MountId::new(42), spec);
    }
}

#[test]
fn only_registration_owner_can_change_or_remove_terminal_placements() {
    let terminal = TerminalSession::spawn(
        vec!["cmd.exe".into(), "/d".into(), "/q".into()],
        80,
        24,
        || {},
    )
    .unwrap();
    let (tx, _rx) = std::sync::mpsc::channel();
    let wake = Wake::new(
        SessionKey {
            name: "socket-test".into(),
            id: 1,
        },
        tx,
    );
    let mut pane = Pane::listen(wake).unwrap();
    let instance = "abcd".repeat(8);
    let handle = "socket-test-handle".to_string();
    pane.sockets
        .register(&terminal, handle.clone(), instance.clone())
        .unwrap();
    pane.sockets.registrations.insert(
        handle.clone(),
        Registration {
            owner: 1,
            asset: None,
            interactive: true,
        },
    );
    let mount = |owner| ServerEvent::Mount {
        owner,
        instance: instance.clone(),
        size: CellSize { rows: 4, cols: 3 },
        layout: SurfaceMountLayout::at(1, 2),
        ready: None,
    };
    let other = "bacd".repeat(8);
    pane.sockets
        .register(&terminal, "other".into(), other.clone())
        .unwrap();
    pane.sockets.registrations.insert(
        "other".into(),
        Registration {
            owner: 2,
            interactive: false,
            asset: None,
        },
    );
    let update = SurfaceUpdateSpec {
        interactive: Some(true),
        ..Default::default()
    };
    assert_eq!(
        pane.update(&terminal, 2, &other, update),
        Err("invalid_request".into())
    );
    assert_eq!(
        pane.update(&terminal, 1, &instance, update),
        Err("not_mounted".into())
    );
    let layout = SurfaceMountLayout {
        anchoring: SurfaceAnchoring::RelativeTo {
            instance: other,
            row: 1,
            col: 1,
        },
        ..SurfaceMountLayout::at(1, 1)
    };
    assert_eq!(
        pane.place(
            &terminal,
            1,
            &instance,
            CellSize { rows: 1, cols: 1 },
            layout
        ),
        Err("not_owner".into())
    );
    pane.socket_event(&terminal, mount(2));
    assert_eq!(terminal.webview_state(&instance), WebviewState::Unplaced);
    pane.socket_event(&terminal, mount(1));
    assert_eq!(terminal.webview_state(&instance), WebviewState::Visible);
    pane.socket_event(
        &terminal,
        ServerEvent::Unmount {
            owner: 2,
            instance: instance.clone(),
        },
    );
    pane.socket_event(
        &terminal,
        ServerEvent::Unregister {
            owner: 2,
            handle: handle.clone(),
        },
    );
    pane.disconnect_socket(&terminal, 2);
    assert_eq!(terminal.webview_state(&instance), WebviewState::Visible);
    pane.socket_event(
        &terminal,
        ServerEvent::Unmount {
            owner: 1,
            instance: instance.clone(),
        },
    );
    assert_eq!(terminal.webview_state(&instance), WebviewState::Unplaced);
    pane.socket_event(&terminal, mount(1));
    pane.disconnect_socket(&terminal, 1);
    assert_eq!(
        terminal.webview_state(&instance),
        WebviewState::Unregistered
    );
    assert!(!pane.sockets.instances.contains_key(&instance));
    assert!(!pane.sockets.registrations.contains_key(&handle));
}
