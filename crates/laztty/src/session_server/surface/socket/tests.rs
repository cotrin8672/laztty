use super::*;
use crate::session_server::{SessionKey, Wake};
use laztty_core::WebviewState;
use laztty_surface::CellRect;

impl crate::session_server::surface::Surfaces {
    pub(in crate::session_server) fn mount_test_frame(
        &mut self,
        pane: PaneId,
        terminal: &TerminalSession,
        frame: crate::surface_host::Frame,
    ) {
        let instance = "abcd".repeat(8);
        assert!(terminal.register_webview(&instance));
        terminal.mount_webview(&instance, 0, 0, 1, 1).unwrap();
        let mut document = Document::new(23, CellSize { rows: 1, cols: 1 }, true);
        document.frame = Some(frame);
        self.0.get_mut(&pane).unwrap().sockets.mounts.insert(
            MountId::new(42),
            Mounted {
                document,
                instance,
                bridged: true,
            },
        );
    }
}

#[test]
fn socket_focus_follows_the_requesting_view_until_the_next_focus_change() {
    let mut sockets = Sockets::default();
    let mount = MountId::new(42);
    let mut document = Document::new(23, CellSize { rows: 2, cols: 4 }, true);
    document.frame = Some(crate::surface_host::Frame {
        width: 32,
        height: 32,
        ..Default::default()
    });
    let placement = laztty_core::WebviewPlacement {
        id: "abcd".repeat(8),
        row: 0,
        col: 0,
        rows: 2,
        cols: 4,
    };
    sockets.mounts.insert(
        mount,
        Mounted {
            document,
            instance: placement.id.clone(),
            bridged: true,
        },
    );
    let focused = |sockets: &Sockets, view| {
        let mut pages = Vec::new();
        sockets.snapshot(
            view,
            1,
            std::slice::from_ref(&placement),
            &mut { laztty_core::MAX_FRAME_IMAGE_BYTES },
            &mut pages,
        );
        pages[0].focused
    };
    sockets.focused_view = Some(7);
    sockets.apply_focus(Some(mount), None);
    assert!(focused(&sockets, 7));
    assert!(!focused(&sockets, 8));
    // Replaying an already applied event must not steal another GUI's focus.
    sockets.focused_view = Some(8);
    sockets.apply_focus(Some(mount), None);
    assert!(focused(&sockets, 7));
    assert!(!focused(&sockets, 8));
    sockets.apply_focus(None, None);
    assert_eq!(sockets.mounts[&mount].document.focus_owner, None);
    sockets.apply_focus(Some(mount), None);
    assert!(!focused(&sockets, 7));
    assert!(focused(&sockets, 8));

    // A view leaving a pane releases only documents it owns. This path also
    // runs when an external socket focus notification has not caught up yet.
    let (tx, _rx) = std::sync::mpsc::channel();
    let wake = Wake::new(
        SessionKey {
            name: "socket-blur".into(),
            id: 1,
        },
        tx,
    );
    let mut pane = Pane::listen(wake).unwrap();
    pane.sockets = sockets;
    let mut surfaces = crate::session_server::surface::Surfaces::default();
    surfaces.0.insert(1, pane);
    surfaces.release_focus(7, 1);
    assert!(focused(&surfaces.0[&1].sockets, 8));
    surfaces.release_focus(8, 1);
    assert!(!focused(&surfaces.0[&1].sockets, 8));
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
        },
    );
    let mount = |owner| ServerEvent::Mount {
        owner,
        instance: instance.clone(),
        rect: CellRect {
            row: 1,
            col: 2,
            cols: 3,
            rows: 4,
        },
    };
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
