//! The host runs one Windows message pump. Pipe reads never block the STA.
mod capture;
mod input;
mod page;

use super::{
    HostEvent,
    protocol::{Action, Packet, PageEvent},
};
use crate::{
    gui::ComApartment,
    session_wire::{WireCodec, read_with, write_with},
};
use anyhow::{Result, ensure};
use laztty_render::WebViewRoot;
use page::Document;
use std::{
    collections::HashMap,
    io::{self, Write},
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    sync::mpsc::{self, Receiver, TryRecvError},
    thread,
};
use windows_sys::Win32::{
    Foundation::HWND,
    System::{
        Pipes::GetNamedPipeServerProcessId,
        Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION},
    },
    UI::WindowsAndMessaging::*,
};

type Event = HostEvent<PageEvent>;

struct Window(HWND);
impl Window {
    fn new() -> Result<Self> {
        // SAFETY: STATIC is a system window class. The popup is never shown,
        // activated or registered with the shell as an application window.
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                windows_sys::w!("STATIC"),
                std::ptr::null(),
                WS_POPUP,
                0,
                0,
                1920,
                1080,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null(),
            )
        };
        ensure!(!hwnd.is_null(), "create WebView2 host window");
        Ok(Self(hwnd))
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        // SAFETY: This window and its message pump are owned by this STA.
        unsafe {
            DestroyWindow(self.0);
        }
    }
}

fn check_server() -> Result<()> {
    let mut server = 0;
    // SAFETY: stdin remains live. Only the process that created the
    // inherited pipe may transfer ownership of directory handles.
    let ok = unsafe { GetNamedPipeServerProcessId(io::stdin().as_raw_handle(), &mut server) };
    ensure!(ok != 0, "WebView2 host requires a server pipe");
    // SAFETY: This only opens a query handle, whose ownership is transferred
    // into OwnedHandle upon success.
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, server) };
    ensure!(!handle.is_null(), "missing WebView2 server");
    // SAFETY: OpenProcess returned a fresh non-null process handle.
    let handle = unsafe { OwnedHandle::from_raw_handle(handle) };
    ensure!(
        crate::session_pipe::image_path(&handle)? == std::env::current_exe()?.as_os_str(),
        "unexpected WebView2 server"
    );
    Ok(())
}

pub(crate) fn run() -> Result<()> {
    check_server()?;
    let _com = ComApartment::new()?;
    let window = Window::new()?;
    let root = WebViewRoot::new(windows::Win32::Foundation::HWND(window.0))?;
    let (send, receive) = mpsc::sync_channel(64);
    thread::Builder::new()
        .name("WebView2 pipe".into())
        .spawn(move || {
            let mut pipe = io::stdin().lock();
            while let Ok(packet) = read_with::<Packet>(&mut pipe, WireCodec::Binary) {
                if send.send(packet).is_err() {
                    break;
                }
            }
        })?;
    let mut pages = Pages {
        hwnd: window.0,
        root: &root,
        documents: HashMap::new(),
    };
    while pump() && pages.commands(&receive)? {
        pages.tick()?;
        root.commit()?;
        // SAFETY: No event handles. Wake immediately for COM/Win32 traffic,
        // otherwise service commands and animation at the next frame.
        unsafe {
            MsgWaitForMultipleObjectsEx(0, std::ptr::null(), 16, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
        }
    }
    Ok(())
}

fn pump() -> bool {
    let mut msg = MSG::default();
    // SAFETY: Peek, translate and dispatch messages from this STA only.
    unsafe {
        while PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_REMOVE) != 0 {
            if msg.message == WM_QUIT {
                return false;
            }
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    true
}

fn emit(event: Event) -> Result<()> {
    let mut output = io::stdout().lock();
    write_with(&mut output, &event, WireCodec::Binary)?;
    Ok(output.flush()?)
}

struct Pages<'a> {
    hwnd: HWND,
    root: &'a WebViewRoot,
    documents: HashMap<u64, Document>,
}

impl Pages<'_> {
    fn commands(&mut self, receive: &Receiver<Packet>) -> Result<bool> {
        for _ in 0..64 {
            let packet = match receive.try_recv() {
                Ok(packet) => packet,
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => return Ok(false),
            };
            if self.dispatch(packet.id, packet.action).is_err() {
                self.documents.remove(&packet.id);
                emit(Event::Failed { id: packet.id })?;
            }
        }
        Ok(true)
    }
    fn dispatch(&mut self, id: u64, action: Action) -> Result<()> {
        match action {
            Action::Form(..) | Action::Mount(..) => {
                ensure!(!self.documents.contains_key(&id), "duplicate document");
                let document = Document::new(self.hwnd, self.root, action)?;
                self.documents.insert(id, document);
            }
            Action::Close => {
                self.documents.remove(&id);
            }
            _ => {
                if let Some(doc) = self.documents.get_mut(&id) {
                    doc.command(action)?;
                }
            }
        }
        Ok(())
    }
    fn tick(&mut self) -> Result<()> {
        let mut failed = Vec::new();
        for (&id, doc) in &mut self.documents {
            if doc.poll(id).is_err() {
                failed.push(id);
            }
        }
        for id in failed {
            self.documents.remove(&id);
            emit(Event::Failed { id })?;
        }
        Ok(())
    }
}
