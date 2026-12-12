//! Viewport placement, DirectComposition visual clipping, mouse/focus forwarding, and reload.
use anyhow::{Context, Result};
use laztty_surface::Navigation;
use webview2_com::Microsoft::Web::WebView2::Win32::*;
use windows::{
    Win32::{
        Foundation::{POINT, RECT},
        Graphics::Direct2D::Common::D2D_RECT_F,
    },
    core::HSTRING,
};

use super::{Placement, WebView};

impl WebView {
    pub(crate) fn placement(&self) -> Option<Placement> {
        self.placement
            .filter(|placement| self.ready && placement.has_visible_area())
    }

    pub(crate) fn focus(&self) -> Result<()> {
        if let Some(live) = &self.live
            && self.placement().is_some()
        {
            // SAFETY: `live.controller.base` is a live WebView2 controller on this STA.
            unsafe {
                live.controller
                    .base
                    .MoveFocus(COREWEBVIEW2_MOVE_FOCUS_REASON_PROGRAMMATIC)
            }
            .context("move native focus into WebView2")?;
        }
        Ok(())
    }

    /// Receives Win32 mouse flags and a point relative to the full, unclipped viewport.
    pub(crate) fn mouse(&self, kind: u32, keys: u32, data: u32, x: i32, y: i32) -> Result<()> {
        if let Some(live) = &self.live
            && self.placement().is_some()
        {
            // SAFETY: `live.controller.composition` is a live composition controller on this STA.
            unsafe {
                live.controller.composition.SendMouseInput(
                    COREWEBVIEW2_MOUSE_EVENT_KIND(kind as i32),
                    COREWEBVIEW2_MOUSE_EVENT_VIRTUAL_KEYS(keys as i32),
                    data,
                    POINT { x, y },
                )
            }
            .context("send mouse input to WebView2")?;
        }
        Ok(())
    }

    pub(crate) fn place(&mut self, placement: Option<Placement>) -> Result<()> {
        if self.placement != placement {
            self.apply_placement(placement, self.ready, self.placement.map(|old| old.bounds))?;
            self.placement = placement;
        }
        Ok(())
    }

    pub(crate) fn resize_hidden(&mut self, (width, height): (u32, u32)) -> Result<()> {
        if self
            .placement
            .is_none_or(|placement| !placement.has_visible_area())
        {
            self.place(Some(Placement {
                bounds: RECT {
                    right: i32::try_from(width)?,
                    bottom: i32::try_from(height)?,
                    ..RECT::default()
                },
                clip: RECT::default(),
            }))?;
        }
        Ok(())
    }

    pub(crate) fn place_above(&self, sibling: &Self) -> Result<()> {
        self.overlay
            .place_above(&sibling.overlay)
            .context("order the WebView2 visual")
    }

    pub(super) fn apply_placement(
        &self,
        placement: Option<Placement>,
        ready: bool,
        previous_bounds: Option<RECT>,
    ) -> Result<()> {
        let Some(live) = &self.live else {
            return Ok(());
        };
        self.overlay.mark_changed();
        let mut visible = false;
        if let Some(placement) = placement {
            let Placement { bounds, clip } = placement;
            // Clipping a stable viewport during a split only changes its visual.
            if previous_bounds != Some(bounds) {
                // SAFETY: `live.controller.base` is a live WebView2 controller on this STA.
                unsafe { live.controller.base.SetBounds(bounds)? };
            }
            visible = placement.has_visible_area();
            if visible {
                let visual = self.overlay.visual();
                // SAFETY: `visual` is a live `IDCompositionVisual` owned by `self.overlay`.
                unsafe {
                    visual.SetOffsetX2(bounds.left as f32)?;
                    visual.SetOffsetY2(bounds.top as f32)?;
                    visual.SetClip2(&D2D_RECT_F {
                        left: clip.left as f32,
                        top: clip.top as f32,
                        right: clip.right as f32,
                        bottom: clip.bottom as f32,
                    })?;
                }
            }
        }
        // SAFETY: `live.controller.base` is a live WebView2 controller on this STA.
        unsafe { live.controller.base.SetIsVisible(ready && visible)? };
        Ok(())
    }

    pub(crate) fn parent_moved(&self) -> Result<()> {
        if let Some(live) = &self.live {
            // SAFETY: `live.controller.base` is a live WebView2 controller on this STA.
            unsafe { live.controller.base.NotifyParentWindowPositionChanged() }
                .context("update the WebView2 parent position")?;
        }
        Ok(())
    }

    pub(crate) fn reload(&self) -> Result<()> {
        if let Some(live) = &self.live {
            if let Some(page) = self.protocol() {
                if page.controller_ready() {
                    page.navigate(&live.view, &Navigation::Reload)?;
                }
                return Ok(());
            }
            // SAFETY: `live.view` is a live `ICoreWebView2` on this STA.
            unsafe {
                if self.ready {
                    live.view.Reload()
                } else {
                    live.view.Navigate(&HSTRING::from(self.entry_url.as_str()))
                }
            }
            .context("load the local WebView2 page")?;
        }
        Ok(())
    }
}
