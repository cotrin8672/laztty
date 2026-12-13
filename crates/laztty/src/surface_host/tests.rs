use super::*;
use std::{
    io::{self, Read, Write},
    sync::mpsc,
    time::{Duration, Instant},
};
use windows_sys::Win32::UI::WindowsAndMessaging::{WM_LBUTTONDOWN, WM_LBUTTONUP};

const START: &[u8] = b"\n-----WebView-host-----\n";

// A test invocation uses libtest's own executable, so consume its banner
// before switching to the same binary transport as the production host.
pub(super) fn skip_test_header(input: &mut impl Read) -> io::Result<()> {
    let mut header = Vec::new();
    while header.len() < 4096 {
        let mut byte = [0];
        input.read_exact(&mut byte)?;
        header.push(byte[0]);
        if header.ends_with(START) {
            return Ok(());
        }
    }
    Err(io::Error::other("WebView host test did not start"))
}

#[test]
#[ignore = "child entry for the isolated WebView2 test"]
fn child_process() {
    if std::env::var_os("LAZTTY_TEST_SURFACE_CHILD").is_none() {
        return;
    }
    io::stdout().write_all(START).unwrap();
    io::stdout().flush().unwrap();
    std::process::exit(i32::from(run().is_err()));
}

#[test]
#[ignore = "requires an isolated Windows desktop with WebView2"]
fn live_document() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("form.html");
    std::fs::write(&path,r#"<!DOCTYPE html><meta charset="utf-8"><style>body{margin:0}textarea,button{display:block;width:160px;height:64px}</style>
<textarea id="editor"></textarea><button id="send">OK</button>
<script>
let changed=false;
addEventListener("load",()=>new MutationObserver(()=>changed=true).observe(document.body,{childList:true}));
send.onclick=()=>chrome.webview.postMessage({text:editor.value,changed});
</script>"#).unwrap();
    let (signal, receive) = mpsc::channel();
    let host = Host::spawn(move || {
        let _ = signal.send(());
    })
    .unwrap();
    let deadline = Instant::now() + Duration::from_secs(20);
    let next = || {
        receive
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .unwrap();
        host.try_recv().unwrap()
    };
    let id = 19;
    host.send(HostCommand::Form {
        id,
        path,
        size: (320, 220),
    })
    .unwrap();
    assert!(matches!(next(), HostEvent::Ready { id: 19 }));
    // Hidden pages must still load and report Ready without sending a bitmap.
    assert!(matches!(
        receive.recv_timeout(Duration::from_millis(300)),
        Err(mpsc::RecvTimeoutError::Timeout)
    ));
    host.send(HostCommand::Capture { id, visible: true })
        .unwrap();
    assert!(matches!(next(),HostEvent::Frame{id:19,frame} if !frame.png.is_empty()));
    let input = |input| host.send(HostCommand::Input { id, input }).unwrap();
    let click = |y| {
        for kind in [WM_LBUTTONDOWN, WM_LBUTTONUP] {
            input(Input::Mouse {
                kind,
                keys: u32::from(kind == WM_LBUTTONDOWN),
                data: 0,
                x: 24,
                y,
            });
        }
    };
    input(Input::Focus(true));
    click(24);
    input(Input::Preedit("にほん".into()));
    input(Input::Commit("日本".into()));
    host.send(HostCommand::Resize {
        id,
        size: (360, 220),
    })
    .unwrap();
    loop {
        match next() {
            HostEvent::Frame { frame, .. } if frame.width == 360 && frame.caret.is_some() => break,
            HostEvent::Frame { .. } => continue,
            _ => panic!("document failed during editing"),
        }
    }
    click(96);
    loop {
        match next() {
            HostEvent::Frame { .. } => continue,
            HostEvent::Submitted { id: 19, value } => {
                assert_eq!(value, serde_json::json!({"text":"日本","changed":false}));
                break;
            }
            _ => panic!("document failed instead of submitting"),
        }
    }
    host.send(HostCommand::Close { id }).unwrap();
    let root = dir.path().join("registered");
    std::fs::create_dir(&root).unwrap();
    std::fs::write(root.join("index.html"),r#"<!doctype html>
        <style>body{margin:0}div{width:160px;height:100px;background:rgb(22,54,155)}</style><div></div>"#).unwrap();
    let directory =
        cap_std::fs::Dir::open_ambient_dir(&root, cap_std::ambient_authority()).unwrap();
    let spec = MountSpec::new(
        "local".into(),
        "orzma://local/index.html",
        laztty_surface::PlacementSize { rows: 8, cols: 32 },
    );
    host.send(HostCommand::Mount {
        id: 20,
        spec,
        asset: Some(Arc::new(AssetSource::Directory(directory))),
        size: (320, 220),
    })
    .unwrap();
    host.send(HostCommand::Capture {
        id: 20,
        visible: true,
    })
    .unwrap();
    loop {
        match next() {
            HostEvent::Frame { id: 20, frame } => {
                use base64::{Engine as _, engine::general_purpose::STANDARD};
                let data = STANDARD.decode(frame.png).unwrap();
                let mut reader = png::Decoder::new(io::Cursor::new(data))
                    .read_info()
                    .unwrap();
                let mut pixels = vec![0; reader.output_buffer_size().unwrap()];
                let info = reader.next_frame(&mut pixels).unwrap();
                assert_eq!(info.color_type, png::ColorType::Rgba);
                if pixels[..4] != [22, 54, 155, 255] {
                    continue;
                }
                assert_eq!(pixels.last(), Some(&0));
                break;
            }
            HostEvent::Exited | HostEvent::Failed { .. } => panic!("directory-backed mount failed"),
            _ => continue,
        }
    }
}

#[test]
fn stale_input_cannot_start_a_host_and_repeated_launch_failures_are_bounded() {
    let mut guard = Restart::default();
    let now = Instant::now();
    let launch = HostCommand::Form {
        id: 1,
        path: "fixture.html".into(),
        size: (320, 220),
    };
    let input = HostCommand::Input {
        id: 1,
        input: Input::Focus(true),
    };
    assert!(guard.start(&input, now).is_err());
    for _ in 0..3 {
        guard.start(&launch, now).unwrap();
    }
    assert!(guard.start(&launch, now + Duration::from_secs(29)).is_err());
    guard.start(&launch, now + Duration::from_secs(30)).unwrap();
}

#[test]
fn private_transport_keeps_opaque_mount_fields_and_native_only_events() {
    let spec = MountSpec::new(
        "local".into(),
        "orzma://local/index.html",
        laztty_surface::PlacementSize { rows: 8, cols: 32 },
    )
    .with_preload(vec!["window.loaded=true".into()])
    .with_bridge(true)
    .with_interactive(false)
    .with_forward_keys(vec![ForwardChord::new(vec!["ctrl".into()], "b")]);
    let packet = protocol::Packet::new(
        HostCommand::Mount {
            id: 5,
            spec: spec.clone(),
            asset: None,
            size: (640, 480),
        },
        None,
    );
    let mut bytes = Vec::new();
    ciborium::into_writer(&packet, &mut bytes).unwrap();
    let decoded: protocol::Packet = ciborium::from_reader(bytes.as_slice()).unwrap();
    let protocol::Action::Mount(saved, None, (640, 480)) = decoded.action else {
        panic!()
    };
    assert_eq!(MountSpec::from(saved), spec);
    let event = NativePageEvent::UrlChanged("https://example.test/".into());
    assert!(
        matches!(NativePageEvent::from(protocol::PageEvent::from(event)),NativePageEvent::UrlChanged(url) if url=="https://example.test/")
    );
    assert!(
        serde_json::from_str::<NativePageEvent>(
            r#"{"kind":"UrlChanged","url":"https://example.test/"}"#
        )
        .is_err()
    );
}
