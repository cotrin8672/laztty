use crate::{
    LIVE, finish_if_idle, input,
    offline::{self, Offline},
};
use cef::*;
use laztty_webview_protocol::{Command, Reply, Size, send};
use std::{
    cell::Cell,
    io,
    rc::Rc,
    sync::{Arc, Mutex},
};

#[derive(Clone)]
pub(super) struct Page {
    host: BrowserHost,
    size: Arc<Mutex<Size>>,
    original: Option<(Arc<Vec<u8>>, bool)>,
    focused: Rc<Cell<bool>>,
    visible: Rc<Cell<bool>>,
}
impl Page {
    pub fn new(
        id: Option<u64>,
        size: Size,
        bytes: Vec<u8>,
        svg: bool,
        shared: bool,
    ) -> Result<Self, &'static str> {
        let original = shared.then(|| (Arc::new(bytes.clone()), svg));
        let offline = Offline::new(bytes, svg);
        let entry = offline.entry();
        let size = Arc::new(Mutex::new(size));
        let mut client = Document::new(
            ReplyTarget {
                id,
                size: size.clone(),
            },
            offline,
        );
        let mut context =
            request_context_create_context(Some(&RequestContextSettings::default()), None)
                .ok_or("create private context")?;
        let window = WindowInfo {
            windowless_rendering_enabled: 1,
            shared_texture_enabled: shared.into(),
            ..Default::default()
        };
        let browser = browser_host_create_browser_sync(
            Some(&window),
            Some(&mut client),
            Some(&entry),
            Some(&offline::browser_settings()),
            None,
            Some(&mut context),
        )
        .ok_or("create browser")?;
        let host = browser.host().ok_or("get browser host")?;
        Ok(Self {
            host,
            size,
            original,
            focused: Rc::new(Cell::new(false)),
            visible: Rc::new(Cell::new(true)),
        })
    }
    pub fn fallback(mut self, id: u64) {
        let Some((body, svg)) = self.original.take() else {
            return;
        };
        let size = *self.size.lock().unwrap();
        super::dispatch((id, Command::Close, vec![]));
        super::dispatch((
            id,
            Command::Open {
                size,
                svg,
                shared: false,
            },
            Arc::unwrap_or_clone(body),
        ));
        super::dispatch((id, Command::Visible(self.visible.get()), vec![]));
        super::dispatch((id, Command::Focus(self.focused.get()), vec![]));
    }
    pub fn update(&self, cmd: Command) {
        match cmd {
            Command::Resize(size) => {
                *self.size.lock().unwrap() = size;
                self.host.was_resized();
            }
            Command::Visible(visible) => {
                self.visible.set(visible);
                self.host.was_hidden((!visible).into());
            }
            Command::Focus(owned) => {
                self.focused.set(owned);
                self.host.set_focus(owned.into());
            }
            Command::Input(event) => input::send(&self.host, event),
            Command::Repaint => self.host.invalidate(PaintElementType::VIEW),
            Command::Open { .. } | Command::Close | Command::Software => {}
        }
    }
    pub fn release_memory(&self) -> Result<(), &'static str> {
        // Fixed local CDP command on the internal page only. No debugging
        // port or page-controlled parameters. Rejection is non-fatal.
        let result = Arc::new(std::sync::OnceLock::new());
        let mut observer = PressureObserver::new(result.clone());
        let registration = self
            .host
            .add_dev_tools_message_observer(Some(&mut observer));
        let message = br#"{"id":1,"method":"Memory.simulatePressureNotification","params":{"level":"critical"}}"#;
        if self.host.send_dev_tools_message(Some(message)) == 0 {
            return Err("pressure message not submitted");
        }
        if registration.is_none() {
            return Err("cannot register pressure observer");
        }
        // Chromium currently replies inline. Never block the UI thread or
        // claim that a successfully queued request released any VRAM.
        match result.get() {
            Some(true) => Ok(()),
            Some(false) => Err("pressure command rejected"),
            None => Err("pressure result unconfirmed before close"),
        }
    }
    pub fn close(self) {
        self.host.close_browser(1);
    }
}

wrap_dev_tools_message_observer! {
    struct PressureObserver { result: Arc<std::sync::OnceLock<bool>>, }
    impl DevToolsMessageObserver {
        fn on_dev_tools_method_result(&self, _browser: Option<&mut Browser>, id: i32,
            success: i32, _result: Option<&[u8]>) {
            if id == 1 { let _ = self.result.set(success != 0); }
        }
    }
}

// Fallback reuses the wire ID but allocates a new size cell. Only the
// current browser instance may reply, including on renderer termination.
#[derive(Clone)]
pub(super) struct ReplyTarget {
    id: Option<u64>,
    size: Arc<Mutex<Size>>,
}

impl ReplyTarget {
    pub(super) fn internal(&self) -> bool {
        self.id.is_none()
    }

    pub(super) fn current_id(&self) -> Option<u64> {
        let id = self.id?;
        if super::EXIT.get() {
            return None;
        }
        super::PAGES.with_borrow(|pages| self.resolve(pages.get(&id).map(|page| &page.size)))
    }

    fn resolve(&self, registered: Option<&Arc<Mutex<Size>>>) -> Option<u64> {
        self.id
            .filter(|_| registered.is_some_and(|size| Arc::ptr_eq(size, &self.size)))
    }
}

#[test]
fn stale_callbacks_cannot_target_a_reopened_page() {
    let size = Size {
        width: 16,
        height: 16,
    };
    let old = ReplyTarget {
        id: Some(7),
        size: Arc::new(Mutex::new(size)),
    };
    let replacement = ReplyTarget {
        id: old.id,
        size: Arc::new(Mutex::new(size)),
    };
    assert_eq!(old.resolve(None), None);
    assert_eq!(old.resolve(Some(&replacement.size)), None);
    assert_eq!(replacement.resolve(Some(&replacement.size)), Some(7));
}

wrap_client! {
    struct Document {
        target: ReplyTarget,
        policy: Offline,
    }
    impl Client {
        fn render_handler(&self) -> Option<RenderHandler> {
            Some(Paint::new(self.target.clone()))
        }
        fn life_span_handler(&self) -> Option<LifeSpanHandler> {
            Some(Life::new())
        }
        fn request_handler(&self) -> Option<RequestHandler> {
            Some(self.policy.request_handler(self.target.clone()))
        }
        fn context_menu_handler(&self) -> Option<ContextMenuHandler> {
            Some(self.policy.context_menu_handler())
        }
        fn dialog_handler(&self) -> Option<DialogHandler> {
            Some(self.policy.dialog_handler())
        }
        fn download_handler(&self) -> Option<DownloadHandler> {
            Some(self.policy.download_handler())
        }
        fn jsdialog_handler(&self) -> Option<JsdialogHandler> {
            Some(self.policy.jsdialog_handler())
        }
        fn permission_handler(&self) -> Option<PermissionHandler> {
            Some(self.policy.permission_handler())
        }
    }
}

wrap_render_handler! {
    struct Paint {
        target: ReplyTarget,
    }
    impl RenderHandler {
        fn on_accelerated_paint(&self, _browser: Option<&mut Browser>, kind: PaintElementType,
            _dirty: Option<&[Rect]>, info: Option<&AcceleratedPaintInfo>) {
            if kind != PaintElementType::VIEW { return }
            let Some(info) = info else { return };
            let Some(id) = self.target.current_id() else { return };
            let size = *self.target.size.lock().unwrap();
            let reply = match super::gpu::paint(id, size, info.shared_texture_handle) {
                Ok(Some(token)) => Reply::Shared(size, token),
                Ok(None) => return,
                Err(e) if super::gpu::busy(&e) => Reply::Busy,
                Err(e) => Reply::Unavailable(e.to_string()),
            };
            let _ = send(io::stdout().lock(), id, &reply, &[]);
        }
        fn view_rect(&self, _browser: Option<&mut Browser>, rect: Option<&mut Rect>) {
            if let Some(r) = rect {
                let size = *self.target.size.lock().unwrap();
                r.width = size.width as i32;
                r.height = size.height as i32;
            }
        }
        fn on_paint(
            &self,
            _browser: Option<&mut Browser>,
            kind: PaintElementType,
            _dirty: Option<&[Rect]>,
            buffer: *const u8,
            width: i32,
            height: i32,
        ) {
            let Some(id) = self.target.current_id() else { return };
            let size = *self.target.size.lock().unwrap();
            if kind != PaintElementType::VIEW
                || buffer.is_null()
                || (width, height) != (size.width as i32, size.height as i32)
            {
                return;
            }
            let Ok(len) = size.bytes() else { return };
            // SAFETY: CEF guarantees a complete BGRA view during this callback. The
            // pipe has a dedicated reader and retains no borrowed memory.
            let bytes = unsafe { std::slice::from_raw_parts(buffer, len) };
            let _ = send(io::stdout().lock(), id, &Reply::Paint(size), bytes);
        }
    }
}

wrap_life_span_handler! {
    struct Life;
    impl LifeSpanHandler {
        fn on_before_close(&self, _browser: Option<&mut Browser>) {
            LIVE.set(LIVE.get().saturating_sub(1));
            finish_if_idle();
        }
        fn on_before_popup(
            &self,
            _b: Option<&mut Browser>,
            _f: Option<&mut Frame>,
            _id: i32,
            _url: Option<&CefString>,
            _name: Option<&CefString>,
            _disposition: WindowOpenDisposition,
            _gesture: i32,
            _features: Option<&PopupFeatures>,
            _window: Option<&mut WindowInfo>,
            _client: Option<&mut Option<Client>>,
            _settings: Option<&mut BrowserSettings>,
            _extra: Option<&mut Option<DictionaryValue>>,
            _access: Option<&mut i32>,
        ) -> i32 {
            1
        }
    }
}
