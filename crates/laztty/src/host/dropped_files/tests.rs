use std::{
    fs::{self, File},
    io::Write,
    os::windows::ffi::OsStrExt,
    path::{Path, PathBuf},
    ptr::{from_ref, null_mut},
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use windows::Win32::{
    Foundation::POINTL,
    System::{
        Com::IDataObject,
        Ole::{DROPEFFECT_COPY, DROPEFFECT_NONE, IDropTarget},
        SystemServices::MODIFIERKEYS_FLAGS,
    },
};
use windows_core::{HRESULT, Interface};
use windows_sys::Win32::{
    Foundation::{HANDLE, POINT},
    Graphics::Gdi::ClientToScreen,
    System::Console::{
        ENABLE_PROCESSED_OUTPUT, ENABLE_VIRTUAL_TERMINAL_INPUT, ENABLE_VIRTUAL_TERMINAL_PROCESSING,
        GetStdHandle, ReadConsoleW, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, SetConsoleMode,
        WriteConsoleW,
    },
    UI::Shell::{ILCreateFromPathW, ILFindLastID, ILFree, SHCreateDataObject},
};
use winit::{
    application::ApplicationHandler,
    event_loop::{ActiveEventLoop, EventLoop, EventLoopProxy},
    platform::windows::EventLoopBuilderExtWindows,
};

use crate::{
    config::{LaunchCommand, LaunchTarget},
    host::Wake,
    options::Options,
};
use laztty_session::Direction;

const CHILD: &str = "host::dropped_files::tests::console_fixture";
const KEYS: MODIFIERKEYS_FLAGS = MODIFIERKEYS_FLAGS(0);
const FIXTURE_MARKER: &str = "osc72-child";

#[test]
fn dropped_shell_paths_keep_shell_specific_quotes() {
    let paths = [PathBuf::from(r"C:\日本語\O'Brien x")];
    let quote = |program| super::shell_paste_text(&paths, program);
    assert_eq!(quote(None), r#""C:\日本語\O'Brien x" "#);
    assert_eq!(quote(Some("nu.exe")), r#""C:\\日本語\\O'Brien x" "#);
    assert_eq!(quote(Some("PowerShell.exe")), r"'C:\日本語\O''Brien x' ");
}

#[test]
fn file_drag_state_machine_tracks_gesture_threshold_hover_and_forget() {
    use crate::session_wire::{Command, Request};
    use laztty_core::{DndEvent, DndInput, KittyDropPosition};

    let mut drag = super::FileDrag::default();
    let start = POINT { x: 100, y: 100 };
    let pos = KittyDropPosition {
        col: 1,
        row: 2,
        x: 10,
        y: 20,
    };
    drag.press(start, 7, pos);
    // Cancelling before the threshold is exceeded clears the press without emitting CancelGesture.
    assert!(drag.cancel_gesture().is_none());
    drag.press(start, 7, pos);
    // Exact boundary (+4, +4) and minimum clamp `(0, 0) -> max(1)` stay below threshold.
    assert!(
        drag.move_gesture_within(POINT { x: 104, y: 104 }, (4, 4))
            .is_none()
    );
    assert!(
        drag.move_gesture_within(POINT { x: 101, y: 100 }, (0, 0))
            .is_none()
    );
    let (pane, input) = drag
        .move_gesture_within(POINT { x: 105, y: 100 }, (4, 4))
        .expect("past threshold triggers gesture");
    assert_eq!(pane, 7);
    let gesture_id = match input {
        DndInput::Gesture { gesture, .. } => gesture,
        other => panic!("unexpected input: {other:?}"),
    };
    // Moving further does not re-trigger the same offered gesture.
    assert!(
        drag.move_gesture_within(POINT { x: 130, y: 100 }, (4, 4))
            .is_none()
    );

    let (sender, rx) = crate::session_client::DndSender::for_test();
    let hub = crate::dnd::DndHub::new(|| {});
    let link = crate::dnd::PaneLink::Session { pane: 7, sender };
    // Mismatched gesture id does not set pending_drag.
    drag.handle_event(
        &hub,
        7,
        link.clone(),
        DndEvent::DragStart {
            generation: 1,
            gesture: gesture_id + 99,
            operations: 1,
            mimes: vec![],
            presented: vec![],
            machine: None,
        },
    );
    assert!(drag.take_drag().is_none());
    assert!(matches!(
        rx.try_recv().unwrap(),
        Request::Command {
            command: Command::KittyDnd {
                input: DndInput::Started {
                    generation: 1,
                    error: Some(_),
                },
                ..
            },
            ..
        }
    ));

    // Matching gesture authorizes take_drag, and forget_pane clears hover/protocol/gesture.
    drag.handle_event(
        &hub,
        7,
        link,
        DndEvent::DragStart {
            generation: 2,
            gesture: gesture_id,
            operations: 1,
            mimes: vec!["text/plain".into()],
            presented: vec![],
            machine: None,
        },
    );
    let plan = drag.take_drag().expect("matching gesture yields plan");
    assert_eq!((plan.pane, plan.generation), (7, 2));

    // Cancel after gesture offered emits CancelGesture.
    let (cancelled_pane, cancel_input) = drag.cancel_gesture().expect("offered gesture cancels");
    assert_eq!(cancelled_pane, 7);
    assert!(matches!(
        cancel_input,
        DndInput::CancelGesture { gesture } if gesture == gesture_id
    ));

    let (hover_id, _) = drag.hover(7, pos, crate::dnd::incoming::DropOffer::FILES, 1);
    drag.protocol_panes.insert(7);
    assert_eq!(drag.pane, Some((7, hover_id)));
    // Missing link still clears pane and protocol_panes in end_drag.
    assert!(drag.end_drag(|_| None).is_ok());
    assert!(drag.pane.is_none());
    assert!(drag.protocol_panes.is_empty());

    // Live link receives Leave on end_drag, and forget_pane also clears pending gesture.
    let (sender2, rx2) = crate::session_client::DndSender::for_test();
    let link2 = crate::dnd::PaneLink::Session {
        pane: 7,
        sender: sender2,
    };
    drag.hover(7, pos, crate::dnd::incoming::DropOffer::FILES, 1);
    drag.protocol_panes.insert(7);
    drag.end_drag(|_| Some(link2)).expect("leave sent");
    assert!(matches!(
        rx2.try_recv().unwrap(),
        Request::Command {
            command: Command::KittyDnd {
                input: DndInput::Leave,
                ..
            },
            ..
        }
    ));
    drag.press(start, 7, pos);
    drag.move_gesture_within(POINT { x: 110, y: 100 }, (4, 4));
    drag.forget_pane(7);
    assert!(drag.cancel_gesture().is_none());
}

// Build the same CF_HDROP IDataObject Explorer offers, without changing the clipboard.
fn shell_data_object(path: &Path) -> Result<IDataObject> {
    let wide = |path: &Path| {
        path.as_os_str()
            .encode_wide()
            .chain(Some(0))
            .collect::<Vec<_>>()
    };
    let parent = wide(path.parent().context("file must have a parent")?);
    let path = wide(path);
    let mut object = null_mut();
    // SAFETY: Both PIDLs remain live until SHCreateDataObject has copied them.
    unsafe {
        let parent = ILCreateFromPathW(parent.as_ptr());
        let path = ILCreateFromPathW(path.as_ptr());
        let status = if parent.is_null() || path.is_null() {
            windows::Win32::Foundation::E_FAIL
        } else {
            let child = ILFindLastID(path).cast_const();
            HRESULT(SHCreateDataObject(
                parent,
                1,
                &child,
                null_mut(),
                from_ref(&IDataObject::IID).cast(),
                &mut object,
            ))
        };
        ILFree(path);
        ILFree(parent);
        status.ok()?;
        Ok(IDataObject::from_raw(object))
    }
}

fn until(mut ready: impl FnMut() -> bool) -> Result<()> {
    let limit = Instant::now() + Duration::from_secs(8);
    while !ready() {
        ensure!(Instant::now() < limit, "OSC 72 fixture timed out");
        thread::sleep(Duration::from_millis(15));
    }
    Ok(())
}

fn negotiate(target: &IDropTarget, data: &IDataObject, point: POINTL) -> Result<()> {
    let mut effect = DROPEFFECT_COPY;
    // SAFETY: The data object, effect, and registered target are live on this STA.
    unsafe { target.DragEnter(data, KEYS, point, &mut effect)? };
    ensure!(
        effect == DROPEFFECT_NONE,
        "copy accepted before the client replied"
    );
    until(|| {
        effect = DROPEFFECT_COPY;
        // SAFETY: `target` is a live `IDropTarget` COM object on this test STA.
        unsafe { target.DragOver(KEYS, point, &mut effect) }.unwrap();
        effect == DROPEFFECT_COPY
    })
}

struct NativeDropTest {
    directory: PathBuf,
    proxy: EventLoopProxy<Wake>,
    result: Option<Result<()>>,
}

impl ApplicationHandler<Wake> for NativeDropTest {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        self.result = Some(self.run(event_loop));
        event_loop.exit();
    }

    fn window_event(
        &mut self,
        _: &ActiveEventLoop,
        _: winit::window::WindowId,
        _: winit::event::WindowEvent,
    ) {
    }
}

impl NativeDropTest {
    fn run(&self, event_loop: &ActiveEventLoop) -> Result<()> {
        let left = self.directory.join("left");
        let right = self.directory.join("right");
        fs::create_dir(&left)?;
        fs::create_dir(&right)?;
        fs::write(left.join(FIXTURE_MARKER), [])?;
        fs::write(right.join(FIXTURE_MARKER), [])?;
        let dropped = self.directory.join("日本語 file.txt");
        fs::write(&dropped, b"fixture")?;
        let command = [
            std::env::current_exe()?.to_string_lossy().into_owned(),
            "--ignored".into(),
            "--exact".into(),
            CHILD.into(),
            "--nocapture".into(),
        ];
        let options = Options::parse(
            [
                "--no-config".into(),
                "--background=opaque".into(),
                "--cwd".into(),
                left.to_string_lossy().into_owned(),
                "--".into(),
            ]
            .into_iter()
            .chain(command.clone()),
        )?
        .context("fixture options")?;
        let dispatch = crate::host::WindowDispatch::create(
            event_loop,
            options,
            None,
            self.proxy.clone(),
            Default::default(),
        )?;
        let (left_id, right_id) = {
            let mut model = dispatch.model.borrow_mut();
            let crate::host::Model::Direct(host) = &mut *model else {
                unreachable!()
            };
            // Exercise the OLE data object against two settled drop targets.
            host.animations_enabled = false;
            let left_id = host.session.active_id();
            host.open_session(
                Some(LaunchTarget::Command(&LaunchCommand {
                    label: None,
                    args: command.into(),
                    cwd: Some(right.clone()),
                })),
                Some(Direction::Right),
            )?;
            (left_id, host.session.active_id())
        };
        let target = dispatch
            .file_drop_target
            .borrow()
            .as_ref()
            .context("Windows OLE registration")?
            .target
            .clone();
        let (left_point, right_point) = {
            let model = dispatch.model.borrow();
            let crate::host::Model::Direct(host) = &*model else {
                unreachable!()
            };
            let point = |pane| {
                let grid = host.pane_grid(pane, host.session.visible_rect(pane).unwrap());
                let (width, height) = host.renderer.cell_size();
                let (x, y) = grid.local_pixel((0, 0));
                let mut point = POINT {
                    x: (i64::from(width) * 2 - x) as i32,
                    y: (i64::from(height) - y) as i32,
                };
                // SAFETY: Use the native window to convert its pane point to screen pixels.
                assert_ne!(unsafe { ClientToScreen(host.hwnd, &mut point) }, 0);
                POINTL {
                    x: point.x,
                    y: point.y,
                }
            };
            (point(left_id), point(right_id))
        };
        let on_screen = |pane, text: &str| {
            let model = dispatch.model.borrow();
            let crate::host::Model::Direct(host) = &*model else {
                unreachable!()
            };
            let frame = host.session.session(pane).unwrap().snapshot();
            frame
                .cells
                .iter()
                .map(|cell| cell.text.as_str())
                .collect::<String>()
                .contains(text)
        };
        until(|| on_screen(left_id, "DND-READY") && on_screen(right_id, "DND-READY"))?;
        let data = shell_data_object(&dropped)?;
        let left_log = || fs::read_to_string(left.join("input")).unwrap_or_default();
        let right_log = || fs::read_to_string(right.join("input")).unwrap_or_default();

        negotiate(&target, &data, left_point)?;
        let mut effect = DROPEFFECT_COPY;
        // SAFETY: `target` is a live `IDropTarget` COM object on this test STA.
        unsafe { target.DragOver(KEYS, right_point, &mut effect)? };
        until(|| left_log().contains("t=m:x=-1:y=-1"))?;
        ensure!(!left_log().contains("t=M:") && !right_log().contains("file.txt"));
        // SAFETY: `target` is a live `IDropTarget` COM object on this test STA.
        unsafe { target.DragLeave()? };

        // Release into the inactive pane. Wait for its program to request the URI.
        negotiate(&target, &data, left_point)?;
        effect = DROPEFFECT_COPY;
        // SAFETY: `target` and `data` are live COM objects on this test STA.
        unsafe { target.Drop(&data, KEYS, left_point, &mut effect)? };
        ensure!(effect == DROPEFFECT_COPY);
        let uri = format!(
            "{}\r\n",
            url::Url::from_file_path(&dropped)
                .ok()
                .context("fixture URI")?
        );
        let encoded = STANDARD.encode(uri);
        until(|| left_log().contains(&encoded))?;
        ensure!(left_log().contains("t=M:x=2:y=1") && left_log().matches("t=M:").count() == 1);
        ensure!(!right_log().contains("file.txt") && !right_log().contains("t=M:"));

        // A client opting out after hover must not silently get a legacy paste.
        negotiate(&target, &data, left_point)?;
        {
            let model = dispatch.model.borrow();
            let crate::host::Model::Direct(host) = &*model else {
                unreachable!()
            };
            host.session.session(left_id).unwrap().write(b"!")?;
        }
        until(|| on_screen(left_id, "DND-CANCELLED"))?;
        effect = DROPEFFECT_COPY;
        // SAFETY: `target` and `data` are live COM objects on this test STA.
        unsafe { target.Drop(&data, KEYS, left_point, &mut effect)? };
        ensure!(effect == DROPEFFECT_NONE);
        ensure!(!left_log().contains("file.txt") && left_log().matches("t=M:").count() == 1);

        // A deliberate release on the plain pane retains the existing paste path.
        effect = DROPEFFECT_COPY;
        // SAFETY: `target` and `data` are live COM objects on this test STA.
        unsafe { target.DragEnter(&data, KEYS, right_point, &mut effect)? };
        ensure!(effect == DROPEFFECT_COPY);
        // SAFETY: `target` and `data` are live COM objects on this test STA.
        unsafe { target.Drop(&data, KEYS, right_point, &mut effect)? };
        ensure!(effect == DROPEFFECT_COPY);
        until(|| right_log().contains("日本語 file.txt"))?;
        ensure!(!right_log().contains("t=M:"));
        Ok(())
    }
}

#[test]
#[ignore = "requires a Windows desktop and the packaged ConPTY beside the test executable"]
fn native_ole_routes_drops_to_the_release_pane() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let event_loop = EventLoop::<Wake>::with_user_event()
        .with_any_thread(true)
        .build()?;
    let mut check = NativeDropTest {
        directory: directory.path().into(),
        proxy: event_loop.create_proxy(),
        result: None,
    };
    event_loop.run_app(&mut check)?;
    check.result.context("window was never created")?
}

fn console_write(output: HANDLE, text: &str) {
    let text = text.encode_utf16().collect::<Vec<_>>();
    let mut written = 0;
    // SAFETY: Pass the live Console handle and temporary UTF-16 buffer.
    assert_ne!(
        // SAFETY: `output` is a valid console handle and `text` holds the specified UTF-16 slice.
        unsafe {
            WriteConsoleW(
                output,
                text.as_ptr(),
                text.len() as u32,
                &mut written,
                null_mut(),
            )
        },
        0
    );
    assert_eq!(written as usize, text.len());
}

#[test]
#[ignore = "spawned inside ConPTY by native_ole_routes_drops_to_the_release_pane"]
fn console_fixture() -> Result<()> {
    let directory = std::env::current_dir()?;
    if !directory.join(FIXTURE_MARKER).is_file() {
        return Ok(());
    }
    let left = directory.ends_with("left");
    let mut log = File::create("input")?;
    // SAFETY: The fixture only changes the console modes of its own PTY child.
    let (input, output) = unsafe {
        let input = GetStdHandle(STD_INPUT_HANDLE);
        let output = GetStdHandle(STD_OUTPUT_HANDLE);
        ensure!(SetConsoleMode(input, ENABLE_VIRTUAL_TERMINAL_INPUT) != 0);
        ensure!(
            SetConsoleMode(
                output,
                ENABLE_PROCESSED_OUTPUT | ENABLE_VIRTUAL_TERMINAL_PROCESSING
            ) != 0
        );
        (input, output)
    };
    if left {
        console_write(output, "\x1b]72;t=a:i=19;text/uri-list\x1b\\");
    }
    console_write(output, "\r\nDND-READY\r\n");
    let mut input_buffer = [0u16; 1024];
    let mut pending = String::new();
    loop {
        let mut read = 0;
        // SAFETY: Read into the entire initialized buffer from the live child console.
        if unsafe {
            ReadConsoleW(
                input,
                input_buffer.as_mut_ptr().cast(),
                input_buffer.len() as u32,
                &mut read,
                null_mut(),
            )
        } == 0
            || read == 0
        {
            return Ok(());
        }
        let chunk = String::from_utf16_lossy(&input_buffer[..read as usize]);
        log.write_all(chunk.as_bytes())?;
        if left && chunk.contains('!') {
            console_write(output, "\x1b]72;t=A:i=19\x1b\\\r\nDND-CANCELLED\r\n");
        }
        pending.push_str(&chunk);
        while let Some(end) = pending.find("\x1b\\") {
            let record = pending.drain(..end + 2).collect::<String>();
            if left && record.contains("\x1b]72;t=m:") && !record.contains("x=-1") {
                console_write(output, "\x1b]72;t=m:o=1:i=19;text/uri-list\x1b\\");
            } else if left && record.contains("\x1b]72;t=M:") {
                console_write(output, "\x1b]72;t=r:x=1:i=19\x1b\\");
            }
        }
    }
}
