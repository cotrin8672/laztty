use super::{super::Frame, Event, emit};
use anyhow::{Result, ensure};
use serde_json::{Value, json};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    time::{Duration, Instant},
};
use webview2_com::{self as wv, Microsoft::Web::WebView2::Win32::*};
use windows::core::HSTRING;

pub(super) fn call(
    view: &ICoreWebView2,
    method: &str,
    params: Value,
    mut done: impl FnMut(Option<String>) + 'static,
) -> Result<()> {
    let handler =
        wv::CallDevToolsProtocolMethodCompletedHandler::create(Box::new(move |status, json| {
            done(status.is_ok().then_some(json));
            Ok(())
        }));
    // SAFETY: This STA owns the view. WebView2 copies the method and JSON
    // before returning and retains its COM reference to the callback.
    unsafe {
        view.CallDevToolsProtocolMethod(
            &HSTRING::from(method),
            &HSTRING::from(params.to_string()),
            &handler,
        )?;
    }
    Ok(())
}

#[derive(Default)]
struct Pending {
    failed: Cell<bool>,
    caret: Cell<Option<[i32; 2]>>,
    frame: RefCell<Option<Frame>>,
}

#[derive(Default)]
pub(super) struct Capture {
    pub visible: bool,
    pub focused: bool,
    pending: Rc<Pending>,
    last: Option<Frame>,
    started: Option<Instant>,
    after: Option<Instant>,
    retries: u8,
    watched: bool,
}

impl Capture {
    pub fn watch(&mut self, view: &ICoreWebView2) -> Result<()> {
        ensure!(!self.pending.failed.get(), "WebView2 renderer exited");
        if self.watched {
            return Ok(());
        }
        let pending = Rc::downgrade(&self.pending);
        let handler = wv::ProcessFailedEventHandler::create(Box::new(move |_, args| {
            if let (Some(args), Some(pending)) = (args, pending.upgrade()) {
                let mut kind = COREWEBVIEW2_PROCESS_FAILED_KIND_UNKNOWN_PROCESS_EXITED;
                // SAFETY: The args belong to this callback and kind is writable.
                unsafe {
                    args.ProcessFailedKind(&mut kind)?;
                }
                if matches!(
                    kind,
                    COREWEBVIEW2_PROCESS_FAILED_KIND_BROWSER_PROCESS_EXITED
                        | COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_EXITED
                        | COREWEBVIEW2_PROCESS_FAILED_KIND_FRAME_RENDER_PROCESS_EXITED
                ) {
                    pending.failed.set(true);
                }
            }
            Ok(())
        }));
        let mut token = 0;
        // SAFETY: The view owns this event subscription until it closes.
        unsafe {
            view.add_ProcessFailed(&handler, &mut token)?;
        }
        self.watched = true;
        Ok(())
    }
    pub fn tick(&mut self, id: u64, view: &ICoreWebView2, size: (u32, u32)) -> Result<()> {
        if let Some(frame) = self.pending.frame.take() {
            self.started = None;
            if !self.visible {
                return Ok(());
            }
            if frame.png.is_empty() {
                self.retries += 1;
                ensure!(self.retries < 20, "WebView2 screenshot unavailable");
            } else if (frame.width, frame.height) == size {
                self.retries = 0;
                if self.last.as_ref().is_none_or(|last| {
                    last.png != frame.png
                        || last.caret != frame.caret
                        || last.width != frame.width
                        || last.height != frame.height
                }) {
                    emit(Event::Frame {
                        id,
                        frame: frame.clone(),
                    })?;
                    self.last = Some(frame);
                }
            }
        }
        if let Some(started) = self.started {
            ensure!(
                started.elapsed() < Duration::from_secs(10),
                "WebView2 screenshot timed out"
            );
            return Ok(());
        }
        if !self.visible {
            return Ok(());
        }
        let now = Instant::now();
        if self.after.is_some_and(|after| after > now) {
            return Ok(());
        }
        self.started = Some(now);
        self.after = Some(now + Duration::from_millis(66));
        self.begin(view, size)
    }
    fn begin(&self, view: &ICoreWebView2, (width, height): (u32, u32)) -> Result<()> {
        if self.focused {
            let pending = self.pending.clone();
            let expression = include_str!("caret.js");
            call(
                view,
                "Runtime.evaluate",
                json!({"expression":expression,"returnByValue":true}),
                move |result| {
                    let caret = result
                        .and_then(|json| serde_json::from_str::<Value>(&json).ok())
                        .and_then(|result| {
                            serde_json::from_value(result["result"]["value"].clone()).ok()
                        });
                    pending.caret.set(caret);
                },
            )?;
        } else {
            self.pending.caret.set(None);
        }
        let pending = self.pending.clone();
        call(
            view,
            "Page.captureScreenshot",
            json!({"format":"png","fromSurface":true,"captureBeyondViewport":false}),
            move |result| {
                #[derive(serde::Deserialize)]
                struct Image {
                    data: String,
                }
                let png = result
                    .and_then(|s| serde_json::from_str::<Image>(&s).ok())
                    .map(|image| image.data)
                    .unwrap_or_default();
                pending.frame.replace(Some(Frame {
                    width,
                    height,
                    png,
                    caret: pending.caret.get(),
                }));
            },
        )
    }
}
