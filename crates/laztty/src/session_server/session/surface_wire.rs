use crate::{
    session_client::{SessionClient, WindowUpdate},
    session_pipe::{Access, Scope, tests::window_test_pair},
    session_server::{
        Attachment,
        tests::{Harness, fixture, ready_pid},
    },
    session_wire::{Command, Request},
    surface_host::{Frame, HostCommand, Input},
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use std::{
    thread,
    time::{Duration, Instant},
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEHWHEEL, WM_MOUSEMOVE, WM_MOUSEWHEEL,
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

struct RecordedForm {
    pane: u64,
    document: u64,
    _client: std::io::BufReader<std::fs::File>,
    commands: std::sync::mpsc::Receiver<HostCommand>,
}

fn start_form(h: &Harness, name: &str) -> (Option<Attachment>, Option<Attachment>, RecordedForm) {
    let mut owner = None;
    h.ok(
        &mut owner,
        Request::Create {
            name: name.into(),
            launch: fixture(),
        },
    );
    h.wait(&mut owner, ready_pid);
    let session = h.server.get(name).unwrap();
    let other = Some(h.server.attach(session.clone(), true).unwrap());
    let mut guard = session.lock_live();
    let live = guard.as_mut().unwrap();
    let pane = live.last.pane;
    let (client, document, commands) = live
        .launch
        .surfaces
        .record_form_input(pane, live.mux.terminal(pane).unwrap());
    (
        owner,
        other,
        RecordedForm {
            pane,
            document,
            _client: client,
            commands,
        },
    )
}

impl RecordedForm {
    fn input(&self) -> Vec<Input> {
        self.commands
            .try_iter()
            .filter_map(|command| match command {
                HostCommand::Input { id, input } => {
                    assert_eq!(id, self.document);
                    Some(input)
                }
                _ => None,
            })
            .collect()
    }

    fn surface(&self, input: Input) -> Command {
        Command::Surface {
            pane: self.pane,
            id: self.document,
            input,
        }
    }

    fn start_drag(&self, h: &Harness, owner: &mut Option<Attachment>, layout: Option<u64>) {
        for event in [
            Input::Focus(true),
            mouse(WM_LBUTTONDOWN, 1),
            Input::Preedit("に".into()),
        ] {
            h.command(owner, layout, self.surface(event));
        }
        assert!(matches!(self.input().as_slice(), [
            Input::Focus(true),
            Input::Mouse { kind: WM_LBUTTONDOWN, .. },
            Input::Preedit(text)
        ] if text == "に"));
    }
}

fn mouse(kind: u32, keys: u32) -> Input {
    Input::Mouse {
        kind,
        keys,
        data: 0,
        x: 1,
        y: 2,
    }
}

#[test]
fn detach_blurs_a_dragging_form_only_when_its_owner_leaves() {
    let h = Harness::new();
    let name = "surface-detach";
    let (mut owner, other, form) = start_form(&h, name);
    let layout = Some(h.snapshot(&mut owner).layout_revision);
    form.start_drag(&h, &mut owner, layout);
    drop(other);
    assert!(form.input().is_empty());

    let mut remaining = Some(h.server.attach(h.server.get(name).unwrap(), true).unwrap());
    drop(owner);
    // The host unwinds held buttons and preedit on this single blur.
    assert!(matches!(form.input().as_slice(), [Input::Focus(false)]));
    let layout = Some(h.snapshot(&mut remaining).layout_revision);
    // A stale owner would cause a second blur on the next focus transfer.
    form.start_drag(&h, &mut remaining, layout);
    drop(remaining);
    assert!(matches!(form.input().as_slice(), [Input::Focus(false)]));
    h.ok(&mut None, Request::Close { name: name.into() });
}

#[test]
fn switching_panes_and_tabs_blurs_only_the_departing_views_document() {
    let h = Harness::new();
    let name = "surface-blur";
    let (mut owner, mut other, form) = start_form(&h, name);
    let pane = form.pane;
    let layout = Some(h.snapshot(&mut owner).layout_revision);
    h.command(
        &mut owner,
        layout,
        Command::Split(laztty_session::Direction::Right),
    );
    h.wait(&mut owner, ready_pid);
    let split = h.snapshot(&mut owner);
    let layout = Some(split.layout_revision);
    assert_ne!(split.active, pane);
    h.command(&mut owner, layout, Command::FocusPane(pane));
    form.start_drag(&h, &mut owner, layout);
    // The second window cannot end the first window's drag or IME session.
    for event in [
        Input::Focus(false),
        mouse(WM_LBUTTONUP, 0),
        mouse(WM_MOUSEMOVE, 0),
        mouse(WM_MOUSEMOVE, 8),
        Input::leave(),
        Input::Commit("二".into()),
    ] {
        h.command(&mut other, layout, form.surface(event));
    }
    assert!(form.input().is_empty());
    h.command(&mut other, layout, form.surface(mouse(WM_MOUSEWHEEL, 0)));
    assert!(matches!(
        form.input().as_slice(),
        [Input::Mouse {
            kind: WM_MOUSEWHEEL,
            ..
        }]
    ));
    h.command(&mut owner, layout, form.surface(mouse(WM_MOUSEMOVE, 1)));
    assert!(matches!(
        form.input().as_slice(),
        [Input::Mouse {
            kind: WM_MOUSEMOVE,
            keys: 1,
            ..
        }]
    ));
    h.command(&mut owner, layout, Command::FocusPane(split.active));
    assert!(matches!(form.input().as_slice(), [Input::Focus(false)]));
    // The old pane is still visible. A delayed focus request without a new
    // FocusPane must not restart the drag or composition.
    for event in [
        Input::Focus(true),
        Input::Preedit("に".into()),
        mouse(WM_LBUTTONDOWN, 1),
        mouse(WM_MOUSEMOVE, 1),
        Input::Key {
            down: true,
            vk: 65,
            modifiers: 0,
            text: "a".into(),
        },
    ] {
        h.command(&mut owner, layout, form.surface(event));
    }
    assert!(form.input().is_empty());
    assert_eq!(h.snapshot(&mut owner).active, split.active);
    for event in [
        mouse(WM_MOUSEMOVE, 0),
        mouse(WM_MOUSEWHEEL, 8),
        mouse(WM_MOUSEHWHEEL, 0),
        Input::leave(),
    ] {
        h.command(&mut owner, layout, form.surface(event));
        assert_eq!(form.input().len(), 1);
    }
    h.command(&mut owner, layout, Command::FocusPane(pane));
    h.command(&mut owner, layout, form.surface(Input::Focus(true)));
    assert!(matches!(form.input().as_slice(), [Input::Focus(true)]));
    for view in [&mut other, &mut owner] {
        h.command(view, layout, form.surface(Input::Focus(true)));
        assert!(matches!(
            form.input().as_slice(),
            [Input::Focus(false), Input::Focus(true)]
        ));
    }
    h.command(&mut other, layout, Command::NewTab);
    h.wait(&mut other, ready_pid);
    assert!(form.input().is_empty());
    let layout = Some(h.snapshot(&mut owner).layout_revision);
    h.command(&mut owner, layout, Command::FocusTab(1));
    assert_ne!(h.snapshot(&mut owner).active, pane);
    assert!(matches!(form.input().as_slice(), [Input::Focus(false)]));
    h.ok(&mut owner, Request::Close { name: name.into() });
}
