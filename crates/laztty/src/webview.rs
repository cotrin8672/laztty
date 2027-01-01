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
use laztty_webview_protocol::{
    Command, Input, MAX_DOCUMENT, PaintRecovery, Recovery, Reply, Size, TextureId,
};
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
    texture: Option<TextureId>,
    software: bool,
    recovery: PaintRecovery,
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
            texture: None,
            software: false,
            recovery: PaintRecovery::default(),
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

    pub fn place(
        &mut self,
        next_page: Option<(SurfacePlacement, std::rc::Rc<[laztty_geometry::PixelRect]>)>,
    ) -> Result<()> {
        let (placement, changed) = match next_page {
            Some((placement, tiles)) => (Some(placement), self.overlay.set_tiles(tiles)),
            None => (None, false),
        };
        let next = placement.filter(|p| p.has_visible_area());
        if next.is_some()
            && (changed || self.overlay.needs_bgra_upload())
            && let Some(size) = self.painted
        {
            if let Some(token) = self.texture {
                // A failed keyed-mutex acquisition schedules another paint.
                // Until that succeeds, suppress both stale pixels and new hits.
                if changed {
                    self.painted = None;
                }
                if !self.software && !self.recovery.pending() {
                    self.import(size, token)?;
                }
            } else {
                self.overlay
                    .set_bgra(size.width, size.height, &self.pixels)?;
            }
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
                    shared: true,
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

    pub fn has_painted(&self) -> bool {
        self.painted.is_some()
    }

    // A resize can leave the previous texture in use until a new paint.
    pub fn retained_pixels(&self) -> usize {
        [self.opened, self.painted]
            .into_iter()
            .flatten()
            .map(|size| size.width as usize * size.height as usize)
            .max()
            .unwrap_or(0)
    }

    pub fn needs_upload(&self) -> bool {
        self.overlay.needs_bgra_upload()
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

    fn retry_or_fallback(&mut self, reason: impl std::fmt::Display) -> Result<()> {
        let step = self.recovery.failed();
        self.recover(step, reason)
    }

    fn recover(&mut self, step: Recovery, reason: impl std::fmt::Display) -> Result<()> {
        if self.software {
            return Ok(());
        }
        // Explicitly ask for another paint even if the document is static.
        match step {
            Recovery::Repaint => self.send(Command::Repaint),
            Recovery::Software => {
                tracing::warn!(page=self.id,%reason,"CEF switching to software paint");
                self.software = true;
                self.send(Command::Software)
            }
        }
    }

    fn import(&mut self, size: Size, token: TextureId) -> Result<()> {
        if let Err(error) = self
            .overlay
            .set_shared_bgra(size.width, size.height, &token.name())
        {
            return self.retry_or_fallback(error);
        }
        self.recovery.painted();
        if self.texture != Some(token) {
            tracing::debug!(target: crate::logging::WEBVIEW_BOOTSTRAP_TARGET,page=self.id,"CEF shared texture imported");
        }
        self.texture = Some(token);
        self.pixels = Vec::new();
        self.painted(size)
    }

    fn painted(&mut self, size: Size) -> Result<()> {
        if self.painted != Some(size) {
            self.painted = Some(size);
            self.clip()?;
        }
        Ok(())
    }

    pub fn poll(&mut self) -> Result<()> {
        if let Some((reply, pixels)) = self.broker.take(self.id)? {
            match reply {
                Reply::Failed(message) => anyhow::bail!("{message}"),
                Reply::Unavailable(reason) => self.retry_or_fallback(reason)?,
                Reply::Busy => {
                    let step = self.recovery.busy();
                    self.recover(step, "shared texture stayed busy")?;
                }
                Reply::Shared(size, token) if Some(size) == self.opened && !self.software => {
                    self.import(size, token)?;
                }
                Reply::Paint(size) if Some(size) == self.opened => {
                    self.overlay.set_bgra(size.width, size.height, &pixels)?;
                    if self.texture.is_some() || self.painted.is_none() {
                        tracing::debug!(target: crate::logging::WEBVIEW_BOOTSTRAP_TARGET,page=self.id,"CEF software paint imported");
                    }
                    self.texture = None;
                    self.recovery.painted();
                    self.pixels = pixels;
                    self.painted(size)?;
                }
                Reply::Paint(_) | Reply::Shared(..) => {}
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
