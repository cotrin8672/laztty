//! Per-page presentation. Content and view generation come from the session;
//! only the isolated browser process interprets document bytes.
mod broker;
mod input;
mod profile;
mod trust;

use crate::session_wire::Surface;
use anyhow::{Result, ensure};
pub(crate) use broker::Broker;
pub(crate) use broker::finish_shutdown;
use laztty_geometry::SurfacePlacement;
use laztty_render::{CompositionOverlay, WebViewLayer};
use laztty_webview_protocol::{Command, Input, MAX_DOCUMENT, Reply, Size};
use windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F;

pub(crate) struct WebView {
    broker: Broker,
    id: u64,
    svg: bool,
    document: Option<Vec<u8>>,
    overlay: CompositionOverlay,
    placement: Option<SurfacePlacement>,
    opened: Option<Size>,
    painted: Option<Size>,
    pixels: Vec<u8>,
}

impl WebView {
    pub fn new(
        broker: Broker,
        id: u64,
        overlay: CompositionOverlay,
        surface: &Surface,
    ) -> Result<Self> {
        ensure!(
            surface.spec.handle == format!("apc-{}", surface.instance)
                && surface.instance.len() == 32
                && surface.instance.bytes().all(|b| b.is_ascii_hexdigit()),
            "invalid APC document identifier"
        );
        Ok(Self {
            broker,
            id,
            svg: surface.spec.svg,
            document: None,
            overlay,
            placement: None,
            opened: None,
            painted: None,
            pixels: Vec::new(),
        })
    }

    pub fn asset_reply(&mut self, mime: &str, bytes: Vec<u8>, status: u16) -> Result<()> {
        ensure!(
            self.opened.is_none() && self.document.is_none(),
            "duplicate APC document"
        );
        ensure!(
            status == 200 && bytes.len() <= MAX_DOCUMENT,
            "APC document unavailable ({status})"
        );
        let expected = if self.svg {
            "image/svg+xml"
        } else {
            "text/html"
        };
        ensure!(
            mime.split(';').next() == Some(expected),
            "unexpected APC document format"
        );
        self.document = Some(bytes);
        self.sync_size()
    }

    pub fn place(&mut self, placement: Option<SurfacePlacement>) -> Result<()> {
        let next = placement.filter(|p| p.has_visible_area());
        if next.is_some()
            && self.overlay.needs_bgra_upload()
            && let Some(size) = self.painted
        {
            self.overlay
                .set_bgra(size.width, size.height, &self.pixels)?;
            self.clip()?;
        }
        if self.placement == next {
            return Ok(());
        }
        if self.opened.is_some() && self.placement.is_some() != next.is_some() {
            self.send(Command::Visible(next.is_some()))?;
        }
        self.placement = next;
        self.sync_size()?;
        self.clip()
    }

    fn sync_size(&mut self) -> Result<()> {
        let Some(p) = self.placement else {
            return Ok(());
        };
        let size = Size {
            width: (p.bounds.right - p.bounds.left).try_into()?,
            height: (p.bounds.bottom - p.bounds.top).try_into()?,
        };
        size.bytes()?;
        if let Some(document) = self.document.take() {
            self.broker.send(
                self.id,
                Command::Open {
                    size,
                    svg: self.svg,
                },
                document,
            )?;
            self.opened = Some(size);
        } else if self.opened.is_some_and(|old| old != size) {
            self.send(Command::Resize(size))?;
            self.opened = Some(size);
        }
        Ok(())
    }

    pub fn placement(&self) -> Option<SurfacePlacement> {
        // During resize keep only the part backed by the previous bitmap
        // available for both presentation and hit testing.
        let mut p = self.placement?;
        let painted = self.painted?;
        p.clip.right = p.clip.right.min(painted.width as i32);
        p.clip.bottom = p.clip.bottom.min(painted.height as i32);
        p.has_visible_area().then_some(p)
    }

    fn clip(&self) -> Result<()> {
        let mut rect = D2D_RECT_F::default();
        let visual = self.overlay.visual();
        // SAFETY: the overlay retains this visual on the GUI thread.
        unsafe {
            if let Some(p) = self.placement() {
                visual.SetOffsetX2(p.bounds.left as f32)?;
                visual.SetOffsetY2(p.bounds.top as f32)?;
                rect = D2D_RECT_F {
                    left: p.clip.left as f32,
                    top: p.clip.top as f32,
                    right: p.clip.right as f32,
                    bottom: p.clip.bottom as f32,
                };
            }
            visual.SetClip2(&rect)?;
        }
        self.overlay.mark_changed();
        Ok(())
    }

    pub fn poll(&mut self) -> Result<()> {
        if let Some((reply, pixels)) = self.broker.take(self.id)? {
            match reply {
                Reply::Failed(message) => anyhow::bail!("{message}"),
                Reply::Paint(size) if Some(size) == self.opened => {
                    self.overlay.set_bgra(size.width, size.height, &pixels)?;
                    self.pixels = pixels;
                    if self.painted != Some(size) {
                        self.painted = Some(size);
                        self.clip()?;
                    }
                }
                Reply::Paint(_) => {}
            }
        }
        Ok(())
    }
    pub fn set_layer(&self, layer: WebViewLayer) -> Result<()> {
        Ok(self.overlay.set_layer(layer)?)
    }
    pub fn place_above(&self, below: &Self) -> Result<()> {
        Ok(self.overlay.place_above(&below.overlay)?)
    }
    fn send(&self, cmd: Command) -> Result<()> {
        self.broker.send(self.id, cmd, Vec::new())
    }
    pub fn input(&self, event: Input) -> Result<()> {
        self.send(Command::Input(event))
    }
    pub fn focus(&self) -> Result<()> {
        self.send(Command::Focus(true))
    }
    pub fn set_input_focus(&self, owned: bool) {
        let _ = self.send(Command::Focus(owned));
    }
}

impl Drop for WebView {
    fn drop(&mut self) {
        self.broker.forget(self.id, self.opened.is_some());
    }
}
