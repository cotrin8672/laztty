//! One browser, one navigation, one in-memory document. Chromium must never
//! fall back to a network loader, even if creating our response fails.
mod prompts;
use super::page::ReplyTarget;

use cef::{
    wrapper::byte_read_handler::{ByteReadHandler, ByteStream},
    *,
};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicU64, Ordering},
};

const CSP: &str = concat!(
    "sandbox allow-scripts; default-src 'none'; script-src 'unsafe-inline'; ",
    "style-src 'unsafe-inline'; img-src data: blob:; font-src data:; ",
    "connect-src 'none'; base-uri 'none'; form-action 'none'; worker-src 'none'; ",
    "frame-src 'none'; frame-ancestors 'none'; object-src 'none'; webrtc 'block'"
);

// ICE is independent of URL loading. Remove its entry points in each new
// script world before any document script can run, including about:blank.
wrap_render_process_handler! {
    struct OfflineRenderer;
    impl RenderProcessHandler {
        fn on_context_created(&self, _browser: Option<&mut Browser>, _frame: Option<&mut Frame>,
            context: Option<&mut V8Context>) {
            if let Some(ctx) = context {
                let code = "for (const name of ['RTCPeerConnection','webkitRTCPeerConnection','WebTransport']) {
                    Object.defineProperty(globalThis,name,{value:undefined,writable:false,configurable:false});
                }";
                let mut result=None;
                let mut error=None;
                ctx.eval(Some(&code.into()),None,1,Some(&mut result),Some(&mut error));
            }
        }
    }
}

pub(crate) fn renderer() -> RenderProcessHandler {
    OfflineRenderer::new()
}

pub(crate) fn configure(cmd: &CommandLine) {
    for name in [
        "disable-background-networking",
        "disable-component-update",
        "disable-domain-reliability",
        "disable-extensions",
        "disable-quic",
        "disable-sync",
        "dns-prefetch-disable",
        "no-first-run",
        "no-default-browser-check",
    ] {
        cmd.append_switch(Some(&name.into()));
    }
    for (name, value) in [
        ("host-resolver-rules", "MAP * ~NOTFOUND"),
        ("proxy-server", "http://proxy.invalid:443"),
        ("proxy-bypass-list", "<-loopback>"),
        ("force-webrtc-ip-handling-policy", "disable_non_proxied_udp"),
    ] {
        cmd.append_switch_with_value(Some(&name.into()), Some(&value.into()));
    }
}

pub(crate) fn browser_settings() -> BrowserSettings {
    BrowserSettings {
        windowless_frame_rate: 60,
        default_encoding: "UTF-8".into(),
        javascript_access_clipboard: State::DISABLED,
        javascript_dom_paste: State::DISABLED,
        javascript_close_windows: State::DISABLED,
        local_storage: State::DISABLED,
        chrome_status_bubble: State::DISABLED,
        chrome_zoom_bubble: State::DISABLED,
        ..Default::default()
    }
}

// The UI thread authorizes navigation. Only the IO thread may take the
// payload. Cloning CEF handlers never clones the document or resets the gate.
#[derive(Clone)]
pub(crate) struct Offline(Arc<Page>);

struct Page {
    url: String,
    started: AtomicBool,
    body: Mutex<Option<Vec<u8>>>,
    mime: &'static str,
}

impl Offline {
    pub fn new(html: Vec<u8>, svg: bool) -> Self {
        // Never derive an origin from an untrusted document ID. A reload in
        // a new browser gets its own URL even when the client reuses that ID.
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        Self(Arc::new(Page {
            url: format!("https://orzma-{id}.invalid/"),
            started: AtomicBool::default(),
            body: Mutex::new(Some(html)),
            mime: if svg { "image/svg+xml" } else { "text/html" },
        }))
    }

    pub fn entry(&self) -> CefString {
        self.0.url.as_str().into()
    }

    pub fn request_handler(&self, target: ReplyTarget) -> RequestHandler {
        Navigation::new(self.clone(), target)
    }

    fn allow_navigation(&self, main: bool, redirect: bool, method: &str, url: &str) -> bool {
        main && !redirect
            && method == "GET"
            && url == self.0.url
            && !self.0.started.swap(true, Ordering::AcqRel)
    }

    fn is_entry(&self, request: Option<&Request>) -> bool {
        request.is_some_and(|request| {
            request.resource_type() == ResourceType::MAIN_FRAME
                && CefString::from(&request.method()).to_string() == "GET"
                && CefString::from(&request.url()).to_string() == self.0.url
        })
    }

    fn take(&self) -> Option<Vec<u8>> {
        if !self.0.started.load(Ordering::Acquire) {
            return None;
        }
        self.0.body.lock().ok()?.take()
    }
}

wrap_request_handler! {
    struct Navigation { page: Offline, target: ReplyTarget }
    impl RequestHandler {
        fn on_render_process_terminated(&self, _browser:Option<&mut Browser>,
            _status:TerminationStatus, code:i32, _message:Option<&CefString>) {
            use laztty_webview_protocol::{send,Reply};
            if self.target.internal() && !super::EXIT.get() {
                super::idle::diagnostic(&format!("internal renderer terminated ({code})"));
            }
            let Some(id) = self.target.current_id() else { return };
            let _ = send(std::io::stdout().lock(),id,
                &Reply::Failed(format!("CEF renderer terminated ({code})")), &[]);
        }
        fn on_before_browse(
            &self, _browser: Option<&mut Browser>, frame: Option<&mut Frame>,
            request: Option<&mut Request>, _gesture: i32, redirect: i32,
        ) -> i32 {
            let Some(request) = request else { return 1 };
            i32::from(!self.page.allow_navigation(
                frame.is_some_and(|f| f.is_main() != 0), redirect != 0,
                &CefString::from(&request.method()).to_string(),
                &CefString::from(&request.url()).to_string(),
            ))
        }

        fn on_open_urlfrom_tab(
            &self, _browser: Option<&mut Browser>, _frame: Option<&mut Frame>,
            _url: Option<&CefString>, _disposition: WindowOpenDisposition, _gesture: i32,
        ) -> i32 { 1 }

        fn resource_request_handler(
            &self, _browser: Option<&mut Browser>, _frame: Option<&mut Frame>,
            _request: Option<&mut Request>, navigation: i32, download: i32,
            _initiator: Option<&CefString>, disable_default: Option<&mut i32>,
        ) -> Option<ResourceRequestHandler> {
            if let Some(disable) = disable_default { *disable = 1; }
            Some(OnlyDocument::new(self.page.clone(), navigation != 0 && download == 0))
        }
    }
}

wrap_resource_request_handler! {
    struct OnlyDocument { page: Offline, navigation: bool }
    impl ResourceRequestHandler {
        fn on_before_resource_load(
            &self, _browser: Option<&mut Browser>, _frame: Option<&mut Frame>,
            request: Option<&mut Request>, _callback: Option<&mut Callback>,
        ) -> ReturnValue {
            if self.navigation && self.page.is_entry(request.as_deref()) {
                ReturnValue::CONTINUE
            } else {
                ReturnValue::CANCEL
            }
        }

        fn resource_handler(
            &self, _browser: Option<&mut Browser>, _frame: Option<&mut Frame>,
            request: Option<&mut Request>,
        ) -> Option<ResourceHandler> {
            if !self.navigation || !self.page.is_entry(request.as_deref()) { return None; }
            let data = self.page.take()?;
            let length = data.len() as i64;
            let reader = ByteReadHandler::new(Arc::new(Mutex::new(ByteStream::new(data))));
            Some(Document::new(reader, length, self.page.0.mime))
        }

        fn on_protocol_execution(
            &self, _browser: Option<&mut Browser>, _frame: Option<&mut Frame>,
            _request: Option<&mut Request>, allow_os: Option<&mut i32>,
        ) {
            if let Some(allow) = allow_os { *allow = 0; }
        }
    }
}

// Set headers directly. StreamResourceHandler clones the header multimap
// before calling set_header_map, which requires a mutable map in cef 158.
wrap_resource_handler! {
    struct Document { reader: ReadHandler, length: i64, mime: &'static str }
    impl ResourceHandler {
        fn open(
            &self, _request: Option<&mut Request>, handle: Option<&mut i32>,
            _callback: Option<&mut Callback>,
        ) -> i32 {
            if let Some(handle) = handle { *handle = 1; }
            1
        }

        fn response_headers(
            &self, response: Option<&mut Response>, length: Option<&mut i64>,
            _redirect: Option<&mut CefString>,
        ) {
            let Some(response) = response else { return };
            if let Some(length) = length { *length = self.length; }
            response.set_status(200);
            response.set_status_text(Some(&"OK".into()));
            response.set_mime_type(Some(&self.mime.into()));
            response.set_charset(Some(&"utf-8".into()));
            for (name, value) in [
                ("Content-Security-Policy", CSP),
                ("X-DNS-Prefetch-Control", "off"),
                ("X-Content-Type-Options", "nosniff"),
                ("Referrer-Policy", "no-referrer"),
                ("Cache-Control", "no-store"),
            ] {
                response.set_header_by_name(Some(&name.into()), Some(&value.into()), 1);
            }
        }

        fn read(
            &self, output: *mut u8, capacity: i32, count: Option<&mut i32>,
            _callback: Option<&mut ResourceReadCallback>,
        ) -> i32 {
            let Some(count) = count else { return 0 };
            *count = 0;
            if !output.is_null() && capacity > 0 {
                *count = self.reader.read(output, 1, capacity as usize) as i32;
            }
            i32::from(*count != 0)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_first_exact_top_level_navigation_can_consume_the_document() {
        let page = Offline::new(vec![42], false);
        let other = Offline::new(vec![43], true);
        let entry = &page.0.url;
        let io = page.clone();
        assert_eq!(io.take(), None);
        assert!(!page.allow_navigation(false, false, "GET", entry));
        assert!(!page.allow_navigation(true, true, "GET", entry));
        assert!(!page.allow_navigation(true, false, "POST", entry));
        assert!(!page.allow_navigation(true, false, "GET", &format!("{entry}?x")));
        assert!(!other.allow_navigation(true, false, "GET", entry));
        assert!(page.allow_navigation(true, false, "GET", entry));
        assert!(!io.allow_navigation(true, false, "GET", entry));
        assert_eq!(io.take(), Some(vec![42]));
        assert_eq!(page.take(), None);
        assert_eq!(other.take(), None);
    }
}
