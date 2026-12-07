use std::cell::{OnceCell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use serde_json::{Value, json};
use url::{Origin, Url};
use webview2_com::{self as wv, Microsoft::Web::WebView2::Win32::*};
use windows::core::{HSTRING, IUnknown, Interface, PWSTR};

use super::{
    Inbox, PRINTABLE_KEY_KIND, ProtocolPage, handle_shortcut_message, keys::PrintableKey,
    read_string, shortcut_capture,
};
use crate::webview::allows_local_page;

const READY_KIND: &str = "laztty.keyboard-ready";
const READY_CHANNEL: &str = "laztty.keyboard-state";
const MAX_KEY_MESSAGE: usize = 4096;

#[derive(Default)]
pub(in crate::webview) struct KeyboardFrames {
    view: OnceCell<ICoreWebView2>,
    frames: RefCell<HashMap<usize, ChildFrame>>,
}

#[derive(Clone)]
enum Scope {
    Local(Origin),
    Protocol(Rc<ProtocolPage>),
}

impl Scope {
    fn allows(&self, source: &str) -> bool {
        match self {
            Self::Local(origin) => allows_local_page(source, origin),
            Self::Protocol(page) => Url::parse(source).is_ok_and(|url| page.site.allows(&url)),
        }
    }
}

struct ChildFrame {
    frame: ICoreWebView2Frame2,
    document: Option<String>,
}

impl KeyboardFrames {
    pub(in crate::webview) fn view(&self) -> Option<&ICoreWebView2> {
        self.view.get()
    }

    pub(in crate::webview) fn attach(
        &self,
        view: &ICoreWebView2,
        inbox: &Rc<Inbox>,
        page: Option<Rc<ProtocolPage>>,
        origin: Origin,
    ) -> windows::core::Result<()> {
        self.view.get_or_init(|| view.clone());
        let Ok(view4) = view.cast::<ICoreWebView2_4>() else {
            return Ok(());
        };
        let scope = page.map_or(Scope::Local(origin), Scope::Protocol);
        let inbox = Rc::downgrade(inbox);
        let handler = wv::FrameCreatedEventHandler::create(Box::new(move |_, args| {
            if let (Some(inbox), Some(args)) = (inbox.upgrade(), args) {
                Self::track_frame(&inbox, unsafe { args.Frame()? }, scope.clone())?;
            }
            Ok(())
        }));
        let mut token = 0;
        unsafe { view4.add_FrameCreated(&handler, &mut token) }
    }

    fn track_frame(
        inbox: &Rc<Inbox>,
        frame: ICoreWebView2Frame,
        scope: Scope,
    ) -> windows::core::Result<()> {
        let Ok(frame2) = frame.cast::<ICoreWebView2Frame2>() else {
            return Ok(());
        };
        let id = frame.cast::<IUnknown>()?.as_raw() as usize;
        if inbox.keyboard_frames.frames.borrow().contains_key(&id) {
            return Ok(());
        }

        let messages = {
            let inbox = Rc::downgrade(inbox);
            let scope = scope.clone();
            wv::FrameWebMessageReceivedEventHandler::create(Box::new(move |_, args| {
                if let (Some(inbox), Some(args)) = (inbox.upgrade(), args) {
                    Self::receive(&inbox, id, &scope, &args)?;
                }
                Ok(())
            }))
        };
        let replacement = {
            let inbox = Rc::downgrade(inbox);
            wv::FrameContentLoadingEventHandler::create(Box::new(move |_, _| {
                if let Some(inbox) = inbox.upgrade()
                    && let Some(frame) = inbox.keyboard_frames.frames.borrow_mut().get_mut(&id)
                {
                    frame.document = None;
                }
                Ok(())
            }))
        };
        let destroyed = {
            let inbox = Rc::downgrade(inbox);
            wv::FrameDestroyedEventHandler::create(Box::new(move |_, _| {
                if let Some(inbox) = inbox.upgrade() {
                    inbox.keyboard_frames.frames.borrow_mut().remove(&id);
                }
                Ok(())
            }))
        };
        let mut token = 0;
        unsafe {
            frame2.add_WebMessageReceived(&messages, &mut token)?;
            frame2.add_ContentLoading(&replacement, &mut token)?;
            frame.add_Destroyed(&destroyed, &mut token)?;
        }
        if let Ok(frame7) = frame.cast::<ICoreWebView2Frame7>() {
            let inbox = Rc::downgrade(inbox);
            let children =
                wv::FrameChildFrameCreatedEventHandler::create(Box::new(move |_, args| {
                    if let (Some(inbox), Some(args)) = (inbox.upgrade(), args) {
                        Self::track_frame(&inbox, unsafe { args.Frame()? }, scope.clone())?;
                    }
                    Ok(())
                }));
            unsafe { frame7.add_FrameCreated(&children, &mut token)? };
        }
        inbox.keyboard_frames.frames.borrow_mut().insert(
            id,
            ChildFrame {
                frame: frame2,
                document: None,
            },
        );
        Ok(())
    }

    fn receive(
        inbox: &Inbox,
        id: usize,
        scope: &Scope,
        args: &ICoreWebView2WebMessageReceivedEventArgs,
    ) -> windows::core::Result<()> {
        // The event is tied to this frame by WebView2. Program back-channel and
        // legacy form messages always use the top document's separate callback.
        let source = read_string(|value| unsafe { args.Source(value) })?;
        if !scope.allows(&source) {
            return Ok(());
        }
        let Some(message) = read_key_message(args)? else {
            return Ok(());
        };
        let Some(document) = message.get("document").and_then(Value::as_str) else {
            return Ok(());
        };
        let frames = &inbox.keyboard_frames;
        match message.get("kind").and_then(Value::as_str) {
            Some(READY_KIND)
                if message.get("nonce").and_then(Value::as_str)
                    == Some(inbox.shortcut_nonce.as_str())
                    && document.len() == 32
                    && document.bytes().all(|byte| byte.is_ascii_hexdigit()) =>
            {
                let frame = {
                    let mut entries = frames.frames.borrow_mut();
                    let Some(entry) = entries.get_mut(&id) else {
                        return Ok(());
                    };
                    entry.document = Some(document.to_owned());
                    entry.frame.clone()
                };
                let rules = match scope {
                    Scope::Local(_) => json!({ "version": "0", "rules": [] }),
                    Scope::Protocol(page) => page.forward_keys.borrow().printable_rules(),
                };
                post_to_frame(
                    &frame,
                    document,
                    READY_CHANNEL,
                    &json!({
                        "keys": rules,
                        "shortcuts": shortcut_capture(inbox),
                    }),
                )?;
            }
            Some(super::SHORTCUT_KEY_KIND | PRINTABLE_KEY_KIND)
                if frames
                    .frames
                    .borrow()
                    .get(&id)
                    .and_then(|frame| frame.document.as_deref())
                    == Some(document) =>
            {
                let view = frames.view.get();
                if !handle_shortcut_message(&message, view, inbox)
                    && let (Scope::Protocol(page), Some(view)) = (scope, view)
                    && let Ok(input) = serde_json::from_value::<PrintableKey>(message)
                {
                    page.on_printable_key(input, view, inbox);
                }
            }
            _ => {}
        }
        Ok(())
    }

    pub(super) fn update(&self, channel: &str, payload: &Value) {
        let destinations: Vec<_> = self
            .frames
            .borrow()
            .values()
            .filter_map(|entry| Some((entry.frame.clone(), entry.document.clone()?)))
            .collect();
        for (frame, document) in destinations {
            // A frame can be removed or navigated while a state update is pending.
            let _ = post_to_frame(&frame, &document, channel, payload);
        }
    }
}

fn read_key_message(
    args: &ICoreWebView2WebMessageReceivedEventArgs,
) -> windows::core::Result<Option<Value>> {
    let mut raw = PWSTR::null();
    let status = unsafe { args.WebMessageAsJson(&mut raw) };
    let raw = wv::CoTaskMemPWSTR::from(raw);
    status?;
    let reference = raw.as_ref();
    let wide = reference.as_pcwstr();
    if wide.is_null() {
        return Ok(None);
    }
    let wide = unsafe { wide.as_wide() };
    if wide.len() > MAX_KEY_MESSAGE {
        return Ok(None);
    }
    Ok(String::from_utf16(wide)
        .ok()
        .and_then(|json| serde_json::from_str(&json).ok()))
}

fn post_to_frame(
    frame: &ICoreWebView2Frame2,
    document: &str,
    channel: &str,
    payload: &Value,
) -> windows::core::Result<()> {
    let message = json!({ "document": document, "channel": channel, "frame": payload }).to_string();
    unsafe { frame.PostWebMessageAsJson(&HSTRING::from(message)) }
}
