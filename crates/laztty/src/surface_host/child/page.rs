use super::{
    super::{
        AssetSource,
        protocol::{Action, Asset},
    },
    Event,
    capture::Capture,
    emit, input,
};
use crate::webview::{Page, Placement, WebView};
use anyhow::{Result, ensure};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use laztty_render::WebViewRoot;
use std::{
    collections::{VecDeque, hash_map::Entry},
    os::windows::io::FromRawHandle,
    sync::Arc,
    time::{Duration, Instant},
};
use windows::Win32::Foundation::RECT;
use windows_sys::Win32::Foundation::HWND;

impl Asset {
    fn open(self) -> Result<Arc<AssetSource>> {
        Ok(Arc::new(match self {
            Self::Inline(data) => AssetSource::Inline(Arc::new(STANDARD.decode(data)?)),
            Self::Directory(raw) => {
                // SAFETY: check_server verified the private pipe. The parent
                // used DuplicateHandle for this one mount, transferring sole
                // ownership of this directory handle to this process.
                let file = unsafe { std::fs::File::from_raw_handle(raw as _) };
                AssetSource::Directory(cap_std::fs::Dir::from_std_file(file))
            }
        }))
    }
}

pub(super) struct Document {
    view: WebView,
    size: (u32, u32),
    capture: Capture,
    held: input::Held,
    loading: Option<Instant>,
    pending: VecDeque<(usize, Action)>,
    bytes: usize,
}

impl Document {
    pub fn install(
        hwnd: HWND,
        root: &WebViewRoot,
        mut action: Action,
        entry: Entry<'_, u64, Self>,
    ) -> Result<()> {
        // Own the transferred directory before any fallible operation, even
        // duplicate-id rejection or failure to allocate the composition layer.
        let asset = match &mut action {
            Action::Mount(_, asset, _) => asset.take().map(Asset::open).transpose()?,
            _ => None,
        };
        let Entry::Vacant(entry) = entry else {
            anyhow::bail!("duplicate document");
        };
        let (view, size) = match action {
            Action::Form(path, size) => (
                WebView::start_form(hwnd, root.overlay()?, Page::new(&path)?, || {})?,
                size,
            ),
            Action::Mount(spec, _, size) => (
                WebView::start_protocol(hwnd, root.overlay()?, &spec.into(), asset, || {})?,
                size,
            ),
            _ => anyhow::bail!("missing document"),
        };
        let mut doc = Self {
            view,
            size,
            capture: Capture::default(),
            held: input::Held::default(),
            loading: Some(Instant::now()),
            pending: VecDeque::new(),
            bytes: 0,
        };
        doc.resize(size)?;
        entry.insert(doc);
        Ok(())
    }
    fn resize(&mut self, (width, height): (u32, u32)) -> Result<()> {
        ensure!(
            width > 0
                && height > 0
                && width <= 16384
                && height <= 16384
                && width.saturating_mul(height) <= 16_777_216,
            "invalid web viewport"
        );
        let rect = RECT {
            left: 0,
            top: 0,
            right: width as i32,
            bottom: height as i32,
        };
        self.view.place(Some(Placement {
            bounds: rect,
            clip: rect,
        }))?;
        self.size = (width, height);
        Ok(())
    }
    pub fn command(&mut self, action: Action) -> Result<()> {
        match action {
            Action::Resize(size) => self.resize(size),
            Action::Capture(visible) => {
                self.capture.visible = visible;
                Ok(())
            }
            Action::Input(input) => {
                if let super::super::Input::Focus(focused) = &input {
                    self.capture.focused = *focused;
                }
                self.held
                    .deliver(input, |event| input::deliver(&self.view, event))
            }
            Action::ForwardKeys(keys) => {
                self.view
                    .set_forward_keys(&keys.into_iter().map(Into::into).collect::<Vec<_>>());
                Ok(())
            }
            _ if self.pending.is_empty() && self.can_apply(&action) => self.apply(action),
            _ => {
                let bytes = serde_json::to_vec(&action)?.len();
                ensure!(
                    self.pending.len() < 32 && self.bytes.saturating_add(bytes) <= 4 * 1024 * 1024,
                    "page command backlog exceeded"
                );
                self.bytes += bytes;
                self.pending.push_back((bytes, action));
                Ok(())
            }
        }
    }
    fn can_apply(&self, action: &Action) -> bool {
        if matches!(action, Action::Event(..)) {
            self.view.page_ready()
        } else {
            self.view.controller_ready()
        }
    }
    fn apply(&mut self, action: Action) -> Result<()> {
        match action {
            Action::Navigate(destination) => self.view.navigate(&destination.into()),
            Action::Reply(request, outcome) => self.view.send_page_reply(&request, &outcome),
            Action::Event(name, payload) => self.view.send_page_event(&name, &payload),
            _ => anyhow::bail!("unexpected deferred command"),
        }
    }
    pub fn poll(&mut self, id: u64) -> Result<()> {
        self.view.poll()?;
        ensure!(
            self.loading
                .is_none_or(|started| started.elapsed() < Duration::from_secs(30)),
            "WebView2 startup timed out"
        );
        if let Some(view) = self.view.core() {
            self.capture.watch(view)?;
        }
        while self
            .pending
            .front()
            .is_some_and(|(_, action)| self.can_apply(action))
        {
            let Some((bytes, action)) = self.pending.pop_front() else {
                break;
            };
            self.bytes -= bytes;
            self.apply(action)?;
        }
        if let Some(result) = self.view.pop_submission() {
            emit(Event::Submitted { id, value: result? })?;
        }
        for event in self.view.drain_protocol_events() {
            emit(Event::Protocol {
                id,
                event: event.into(),
            })?;
        }
        if self.view.page_ready()
            && let Some(view) = self.view.core()
        {
            if self.loading.take().is_some() {
                emit(Event::Ready { id })?;
            }
            self.capture.tick(id, view, self.size)?;
        }
        Ok(())
    }
}
