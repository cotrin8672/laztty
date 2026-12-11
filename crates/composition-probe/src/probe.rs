use std::{
    path::PathBuf,
    sync::mpsc::{self, Receiver, TryRecvError},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail, ensure};
use webview2_com::{
    CoTaskMemPWSTR, CreateCoreWebView2CompositionControllerCompletedHandler,
    CreateCoreWebView2EnvironmentCompletedHandler, Microsoft::Web::WebView2::Win32::*,
    WebMessageReceivedEventHandler,
};
use windows::{
    Win32::{
        Foundation::{E_POINTER, HWND, RECT, WAIT_FAILED},
        Graphics::DirectComposition::{DCompositionCreateDevice, IDCompositionDevice},
        System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize},
        UI::WindowsAndMessaging::*,
    },
    core::{HSTRING, Interface, PCWSTR, PWSTR, w},
};

struct Apartment;
impl Drop for Apartment {
    fn drop(&mut self) {
        // SAFETY: `Apartment` is only created after `CoInitializeEx` succeeded on this thread.
        unsafe { CoUninitialize() }
    }
}

struct Window(HWND);
impl Drop for Window {
    fn drop(&mut self) {
        // SAFETY: `self.0` is an owned HWND created on this thread and destroyed once on drop.
        let _ = unsafe { DestroyWindow(self.0) };
    }
}

// All senders are WebView2 callbacks on this STA. Dispatch messages while
// waiting so that environment creation and page scripts can finish.
fn wait_for<T>(rx: Receiver<T>, stage: &str) -> Result<T> {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        match rx.try_recv() {
            Ok(value) => return Ok(value),
            Err(TryRecvError::Disconnected) => bail!("{stage}: callback disconnected"),
            Err(TryRecvError::Empty) => {}
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        ensure!(!remaining.is_zero(), "{stage}: timed out after 30 seconds");
        // SAFETY: Standard Win32 STA message pump on the thread owning the probe window.
        unsafe {
            let mut msg = MSG::default();
            if PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                ensure!(msg.message != WM_QUIT, "{stage}: window closed");
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            } else if MsgWaitForMultipleObjectsEx(
                None,
                remaining.as_millis() as u32,
                QS_ALLINPUT,
                MWMO_INPUTAVAILABLE,
            ) == WAIT_FAILED
            {
                return Err(windows::core::Error::from_thread()).context(stage.to_owned());
            }
        }
    }
}

pub fn run() -> Result<()> {
    let profile =
        PathBuf::from(std::env::var_os("LOCALAPPDATA").context("LOCALAPPDATA is missing")?)
            .join("laztty")
            .join("composition-probe");
    std::fs::create_dir_all(&profile).context("creating WebView2 user data folder")?;
    // SAFETY: Initializes COM STA once for this thread; paired with `Apartment` drop.
    unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()? };
    let _apartment = Apartment;
    // SAFETY: All window class/title strings are valid UTF-16 literals and parameters are valid.
    let window = Window(unsafe {
        CreateWindowExW(
            Default::default(),
            w!("STATIC"),
            w!("laztty composition probe"),
            WS_OVERLAPPEDWINDOW,
            0,
            0,
            320,
            200,
            None,
            None,
            None,
            None,
        )?
    });
    // SAFETY: Creating a DirectComposition device with no DXGI device is valid on an initialized STA.
    let device: IDCompositionDevice =
        unsafe { DCompositionCreateDevice(None) }.context("creating DirectComposition device")?;
    // SAFETY: `device` and `window.0` are valid on this STA thread.
    let target = unsafe { device.CreateTargetForHwnd(window.0, true)? };
    // SAFETY: `device` is a live `IDCompositionDevice`.
    let root = unsafe { device.CreateVisual()? };
    // SAFETY: `target` and `root` belong to the same live `IDCompositionDevice`.
    unsafe { target.SetRoot(&root)? };

    let (tx, rx) = mpsc::channel();
    let handler =
        CreateCoreWebView2EnvironmentCompletedHandler::create(Box::new(move |hr, env| {
            let _ = tx.send(hr.and_then(|_| env.ok_or_else(|| E_POINTER.into())));
            Ok(())
        }));
    // SAFETY: `profile` is a valid `HSTRING` and `handler` is a valid COM callback on this STA.
    unsafe {
        CreateCoreWebView2EnvironmentWithOptions(
            PCWSTR::null(),
            &HSTRING::from(profile.as_path()),
            None,
            &handler,
        )
    }
    .context("starting WebView2 Runtime")?;
    let env = wait_for(rx, "WebView2 environment")??;
    let env3: ICoreWebView2Environment3 = env.cast()?;
    let (tx, rx) = mpsc::channel();
    let handler = CreateCoreWebView2CompositionControllerCompletedHandler::create(Box::new(
        move |hr, controller| {
            let _ = tx.send(hr.and_then(|_| controller.ok_or_else(|| E_POINTER.into())));
            Ok(())
        },
    ));
    // SAFETY: `window.0` and `handler` are valid on this STA thread.
    unsafe { env3.CreateCoreWebView2CompositionController(window.0, &handler)? };
    let composition = wait_for(rx, "composition controller")??;
    let controller: ICoreWebView2Controller = composition.cast()?;
    // SAFETY: `composition`, `controller`, `root`, and `device` are live COM objects on this STA.
    unsafe {
        composition.SetRootVisualTarget(&root)?;
        controller.SetBounds(RECT {
            left: 0,
            top: 0,
            right: 320,
            bottom: 200,
        })?;
        controller.SetIsVisible(true)?;
        device.Commit()?;
    }

    // SAFETY: `controller` is a live `ICoreWebView2Controller` on this STA.
    let webview = unsafe { controller.CoreWebView2()? };
    let (tx, rx) = mpsc::channel();
    let mut token = 0;
    let listener = WebMessageReceivedEventHandler::create(Box::new(move |_, args| {
        let message = args
            .ok_or_else(|| windows::core::Error::from(E_POINTER))
            .and_then(|args| {
                let mut text = PWSTR::null();
                // SAFETY: `args` is a valid COM interface pointer and `text` receives a CoTaskMem string.
                unsafe { args.TryGetWebMessageAsString(&mut text)? };
                Ok(CoTaskMemPWSTR::from(text).to_string())
            });
        let _ = tx.send(message);
        Ok(())
    }));
    // SAFETY: `webview` and `listener` are live COM objects on this STA; `token` is a valid out-pointer.
    unsafe {
        webview.add_WebMessageReceived(&listener, &mut token)?;
        webview.NavigateToString(w!("<!doctype html><title>laztty</title><script>chrome.webview.postMessage(document.title)</script>"))?;
    }
    let reply = wait_for(rx, "HTML to host message");
    // SAFETY: `token` was registered on `webview` above and both COM objects are live on this STA.
    unsafe {
        webview.remove_WebMessageReceived(token)?;
        controller.Close()?;
    }
    ensure!(reply?? == "laztty", "unexpected message from page");
    println!("OK: DirectComposition visual attached, WebView2 page replied: laztty");
    Ok(())
}
