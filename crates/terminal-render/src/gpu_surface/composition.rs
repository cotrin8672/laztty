//! DirectComposition visual tree and overlay layers for the terminal HWND.

use crate::composition_surface::{BgraSource, BgraSurface, SurfaceDevice};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};
use windows::{
    Win32::{Foundation::HWND, Graphics::DirectComposition::*},
    core::Result,
};

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum WebViewLayer {
    Inline,
    Overlay,
}

struct WebViewLayers {
    inline: IDCompositionVisual,
    overlay: IDCompositionVisual,
    drawing: RefCell<Option<Rc<SurfaceDevice>>>,
}

impl WebViewLayers {
    fn parent(&self, layer: WebViewLayer) -> &IDCompositionVisual {
        match layer {
            WebViewLayer::Inline => &self.inline,
            WebViewLayer::Overlay => &self.overlay,
        }
    }
}

pub(super) struct Composition {
    pub(super) device: IDCompositionDevice,
    _target: IDCompositionTarget,
    pub(super) root: IDCompositionVisual,
    layers: Rc<WebViewLayers>,
    pub(super) foreground: IDCompositionVisual,
    pub(super) dirty: Rc<Cell<bool>>,
    pub(super) transactional: Cell<bool>,
}

impl Composition {
    pub(super) fn new(hwnd: HWND) -> Result<Self> {
        // SAFETY: `hwnd` is a valid live window handle and all DirectComposition visuals belong to `device`.
        unsafe {
            let device: IDCompositionDevice = DCompositionCreateDevice2(None)?;
            let target = device.CreateTargetForHwnd(hwnd, true)?;
            let root = device.CreateVisual()?;
            let inline = device.CreateVisual()?;
            let foreground = device.CreateVisual()?;
            let overlay = device.CreateVisual()?;
            // Root content is always below its children. Put socket WebViews
            // below the terminal foreground and front layers above it.
            root.AddVisual(&inline, true, None)?;
            root.AddVisual(&foreground, true, &inline)?;
            root.AddVisual(&overlay, true, &foreground)?;
            target.SetRoot(&root)?;
            Ok(Self {
                device,
                _target: target,
                root,
                layers: Rc::new(WebViewLayers {
                    inline,
                    overlay,
                    drawing: RefCell::default(),
                }),
                foreground,
                dirty: Rc::new(Cell::new(true)),
                transactional: Cell::new(false),
            })
        }
    }

    pub(super) fn commit(&self) -> Result<()> {
        if self.dirty.get() {
            // SAFETY: `self.device` is a live `IDCompositionDevice`.
            unsafe { self.device.Commit()? };
            self.dirty.set(false);
        }
        Ok(())
    }

    pub(super) fn drawing(&self, device: &rune_gpu::Device) -> Result<Rc<SurfaceDevice>> {
        let mut drawing = self.layers.drawing.borrow_mut();
        if let Some(current) = drawing.as_ref() {
            return Ok(Rc::clone(current));
        }
        let next = Rc::new(SurfaceDevice::new(device, &self.device)?);
        *drawing = Some(Rc::clone(&next));
        Ok(next)
    }

    pub(super) fn rebuild_drawing(&self, device: &rune_gpu::Device) -> Result<()> {
        if self.layers.drawing.borrow().is_some() {
            let next = SurfaceDevice::new(device, &self.device)?;
            self.layers.drawing.replace(Some(Rc::new(next)));
        }
        Ok(())
    }

    pub(super) fn add_overlay(&self, layer: WebViewLayer) -> Result<CompositionOverlay> {
        let parent = self.layers.parent(layer);
        // SAFETY: `self.device` is a live `IDCompositionDevice`.
        let visual = unsafe { self.device.CreateVisual()? };
        // SAFETY: `parent` and `visual` belong to `self.device`.
        unsafe { parent.AddVisual(&visual, true, None)? };
        self.dirty.set(true);
        self.transactional.set(true);
        Ok(CompositionOverlay {
            parent: RefCell::new(parent.clone()),
            layers: self.layers.clone(),
            visual,
            pixels: None,
            tiles: Default::default(),
            dirty: Rc::clone(&self.dirty),
        })
    }
}

/// A child visual in one of the WebView layers in the window's composition tree.
pub struct CompositionOverlay {
    parent: RefCell<IDCompositionVisual>,
    layers: Rc<WebViewLayers>,
    visual: IDCompositionVisual,
    pixels: Option<BgraSurface>,
    tiles: Rc<[laztty_geometry::PixelRect]>,
    dirty: Rc<Cell<bool>>,
}

impl CompositionOverlay {
    /// A replacement drawing device cannot reuse the previous upload, even
    /// when a static page has no pending paints and its geometry is unchanged.
    pub fn needs_bgra_upload(&self) -> bool {
        let drawing = self.layers.drawing.borrow();
        matches!((&self.pixels, &*drawing), (Some(frame), Some(device)) if !frame.belongs_to(device))
    }

    /// Full-page local rectangles occupied by virtual cells. A solid page
    /// takes the original single-copy path. Re-upload even static pages on change.
    pub fn set_tiles(&mut self, tiles: Rc<[laztty_geometry::PixelRect]>) -> bool {
        if self.tiles == tiles {
            return false;
        }
        self.tiles = tiles;
        true
    }

    /// Upload one tightly packed premultiplied BGRA8 view. The next composition
    /// commit presents its pixels together with placement and clipping changes.
    pub fn set_bgra(&mut self, width: u32, height: u32, pixels: &[u8]) -> Result<()> {
        self.update_bgra(width, height, BgraSource::Pixels(pixels))
    }

    /// Copy a named keyed-mutex texture from the browser host. Callers can
    /// switch to CPU frames if import or synchronization fails.
    pub fn set_shared_bgra(&mut self, width: u32, height: u32, name: &str) -> Result<()> {
        self.update_bgra(width, height, BgraSource::Shared(name))
    }

    fn update_bgra(&mut self, width: u32, height: u32, source: BgraSource<'_>) -> Result<()> {
        let drawing = self.layers.drawing.borrow();
        let device = drawing.as_ref().ok_or(windows::Win32::Foundation::E_FAIL)?;
        BgraSurface::upload(
            &mut self.pixels,
            device,
            &self.visual,
            width,
            height,
            source,
            &self.tiles,
        )?;
        self.mark_changed();
        Ok(())
    }

    pub fn visual(&self) -> &IDCompositionVisual {
        &self.visual
    }

    /// Move the same visual and controller between parents in one commit.
    pub fn set_layer(&self, layer: WebViewLayer) -> Result<()> {
        let next = self.layers.parent(layer);
        let mut parent = self.parent.borrow_mut();
        if *parent == *next {
            return Ok(());
        }
        self.reparent(&parent, next, None)?;
        *parent = next.clone();
        Ok(())
    }

    pub fn place_above(&self, sibling: &Self) -> Result<()> {
        let parent = self.parent.borrow();
        if *parent != *sibling.parent.borrow() || self.visual == sibling.visual {
            return Err(windows::Win32::Foundation::E_INVALIDARG.into());
        }
        self.reparent(&parent, &parent, Some(&sibling.visual))
    }

    fn reparent(
        &self,
        current: &IDCompositionVisual,
        next: &IDCompositionVisual,
        sibling: Option<&IDCompositionVisual>,
    ) -> Result<()> {
        // SAFETY: All visuals are live on this UI thread and share a device.
        unsafe {
            current.RemoveVisual(&self.visual)?;
            self.mark_changed();
            if let Err(error) = next.AddVisual(&self.visual, true, sibling) {
                // Restore membership when possible. On either failure the host
                // retires the affected controller and removes its input target.
                current.AddVisual(&self.visual, true, None)?;
                return Err(error);
            }
        }
        Ok(())
    }

    /// Record property updates made through `visual()` in the window's next commit.
    pub fn mark_changed(&self) {
        self.dirty.set(true);
    }
}

impl Drop for CompositionOverlay {
    fn drop(&mut self) {
        self.mark_changed();
        // SAFETY: `self.parent` and `self.visual` are live COM objects; removing once on drop is valid.
        unsafe {
            let _ = self.parent.get_mut().RemoveVisual(&self.visual);
        }
    }
}

#[test]
fn webview_layers_commits_page_order_and_removal() -> Result<()> {
    use crate::test_support::HiddenWindow;
    use windows::core::w;

    let window = HiddenWindow::new(w!("WebView layers"))?;
    let root = Composition::new(window.0)?;
    let first = root.add_overlay(WebViewLayer::Inline)?;
    assert_eq!(*first.parent.borrow(), root.layers.inline);
    root.commit()?;
    assert!(!root.dirty.get());

    let second = root.add_overlay(WebViewLayer::Overlay)?;
    assert_ne!(first.visual(), second.visual());
    assert!(root.dirty.get());
    root.commit()?;
    assert!(!root.dirty.get());

    assert!(first.place_above(&second).is_err());
    assert!(!root.dirty.get());
    let visual = first.visual().clone();
    first.set_layer(WebViewLayer::Overlay)?;
    assert_eq!(first.visual(), &visual);
    assert_eq!(*first.parent.borrow(), root.layers.overlay);
    root.commit()?;
    first.place_above(&second)?;
    assert!(root.dirty.get());
    root.commit()?;
    assert!(!root.dirty.get());

    drop(first);
    assert!(root.dirty.get());
    root.commit()?;
    assert!(!root.dirty.get());
    assert!(!window.is_visible());
    Ok(())
}
