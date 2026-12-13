//! DirectComposition visual tree and overlay layers for the terminal HWND.

use std::{cell::Cell, rc::Rc};
use windows::{
    Win32::{Foundation::HWND, Graphics::DirectComposition::*},
    core::Result,
};

pub(super) struct Composition {
    pub(super) device: IDCompositionDevice,
    _target: IDCompositionTarget,
    pub(super) root: IDCompositionVisual,
    pub(super) inline: IDCompositionVisual,
    pub(super) foreground: IDCompositionVisual,
    pub(super) overlay: IDCompositionVisual,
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
            // below the terminal foreground and legacy overlays above it.
            root.AddVisual(&inline, true, None)?;
            root.AddVisual(&foreground, true, &inline)?;
            root.AddVisual(&overlay, true, &foreground)?;
            target.SetRoot(&root)?;
            Ok(Self {
                device,
                _target: target,
                root,
                inline,
                foreground,
                overlay,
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

    pub(super) fn add_overlay(&self, parent: &IDCompositionVisual) -> Result<CompositionOverlay> {
        // SAFETY: `self.device` is a live `IDCompositionDevice`.
        let visual = unsafe { self.device.CreateVisual()? };
        // SAFETY: `parent` and `visual` belong to `self.device`.
        unsafe { parent.AddVisual(&visual, true, None)? };
        self.dirty.set(true);
        self.transactional.set(true);
        Ok(CompositionOverlay {
            parent: parent.clone(),
            visual,
            dirty: Rc::clone(&self.dirty),
        })
    }
}

/// Composition target for a standalone WebView host without a terminal swap chain.
pub struct WebViewRoot(Composition);

impl WebViewRoot {
    pub fn new(hwnd: HWND) -> Result<Self> {
        Composition::new(hwnd).map(Self)
    }

    pub fn overlay(&self) -> Result<CompositionOverlay> {
        self.0.add_overlay(&self.0.overlay)
    }

    pub fn commit(&self) -> Result<()> {
        self.0.commit()
    }
}

/// A child visual in one of the WebView layers in the window's composition tree.
pub struct CompositionOverlay {
    parent: IDCompositionVisual,
    visual: IDCompositionVisual,
    dirty: Rc<Cell<bool>>,
}

impl CompositionOverlay {
    pub fn visual(&self) -> &IDCompositionVisual {
        &self.visual
    }

    pub fn place_above(&self, sibling: &Self) -> Result<()> {
        if self.parent == sibling.parent {
            self.mark_changed();
            // SAFETY: `self.visual` and `sibling.visual` are live children of `self.parent`.
            unsafe {
                self.parent.RemoveVisual(&self.visual)?;
                self.parent.AddVisual(&self.visual, true, &sibling.visual)?;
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
            let _ = self.parent.RemoveVisual(&self.visual);
        }
    }
}

#[test]
fn standalone_webview_root_commits_page_order_and_removal() -> Result<()> {
    use crate::test_support::HiddenWindow;
    use windows::core::w;

    let window = HiddenWindow::new(w!("standalone WebView host"))?;
    let root = WebViewRoot::new(window.0)?;
    let first = root.overlay()?;
    assert_eq!(first.parent, root.0.overlay);
    root.commit()?;
    assert!(!root.0.dirty.get());

    let second = root.overlay()?;
    assert_ne!(first.visual(), second.visual());
    assert!(root.0.dirty.get());
    root.commit()?;
    assert!(!root.0.dirty.get());

    first.place_above(&second)?;
    assert!(root.0.dirty.get());
    root.commit()?;
    assert!(!root.0.dirty.get());

    drop(first);
    assert!(root.0.dirty.get());
    root.commit()?;
    assert!(!root.0.dirty.get());
    assert!(!window.is_visible());
    Ok(())
}
