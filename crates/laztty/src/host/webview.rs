use super::{
    Host, Wake,
    multiplexer::{PaneId, PaneRect},
};
use crate::{
    config::GridWebViewConfig,
    watch::WebAssetsWatcher,
    webview::{Page, Placement, WebView},
};
use anyhow::Result;
use windows::Win32::Foundation::RECT;

pub(super) struct PaneWebView {
    owner: PaneId,
    assets: Option<WebAssetsWatcher>,
    view: Option<WebView>,
}

impl Host {
    pub(super) fn configure_webview(&mut self) {
        self.webview = None;
        self.webview_error = None;
        self.web_assets_deadline = None;
        let Some(config) = &self.options.webview else {
            return;
        };
        let proxy = self.output_proxy.clone();
        let assets = WebAssetsWatcher::new(&config.html, move || {
            let _ = proxy.send_event(Wake::WebAssetsChanged);
        })
        .map_err(|error| eprintln!("laztty: watch WebView2 assets: {error:#}"))
        .ok();
        self.webview = Some(PaneWebView {
            owner: self.session.active_id(),
            assets,
            view: None,
        });
        self.load_webview();
    }

    pub(super) fn reload_webview(&mut self) {
        if let Some(watcher) = self.webview.as_mut().and_then(|web| web.assets.as_mut())
            && let Err(error) = watcher.refresh()
        {
            eprintln!("laztty: watch WebView2 assets: {error:#}");
        }
        self.load_webview();
    }

    fn load_webview(&mut self) {
        let (Some(web), Some(config)) = (&mut self.webview, &self.options.webview) else {
            return;
        };
        let result = (|| -> Result<()> {
            if let Some(view) = &mut web.view {
                return view.reload();
            }
            let page = Page::new(&config.html)?;
            let overlay = self.renderer.add_composition_overlay()?;
            let proxy = self.output_proxy.clone();
            web.view = Some(WebView::start(self.hwnd, overlay, page, move || {
                let _ = proxy.send_event(Wake::WebView);
            })?);
            Ok(())
        })();
        if let Err(error) = result {
            self.webview_failed(error);
            return;
        }
        if self.webview_error.take().is_some() {
            self.invalidate();
        }
        self.place_webview((self.size.0, self.size.1));
    }

    pub(super) fn poll_webview(&mut self) {
        if let Some(view) = self.webview.as_mut().and_then(|web| web.view.as_mut())
            && let Err(error) = view.poll()
        {
            self.webview_failed(error);
        }
    }

    pub(super) fn webview_parent_moved(&mut self) {
        if let Some(view) = self.webview.as_ref().and_then(|web| web.view.as_ref())
            && let Err(error) = view.parent_moved()
        {
            self.webview_failed(error);
        }
    }

    pub(super) fn place_webview(&mut self, client: (u32, u32)) {
        let Some(web) = &mut self.webview else {
            return;
        };
        if self.session.session(web.owner).is_none() {
            self.webview = None;
            self.webview_error = None;
            self.web_assets_deadline = None;
            return;
        }
        let Some(view) = &mut web.view else {
            return;
        };
        let placement = if self.window.is_minimized() == Some(true)
            || self.command_palette.is_some()
            || self.search.is_some()
            || self.copy_mode
            || self.config_error.is_some()
        {
            None
        } else {
            let top = self.renderer.content_top();
            let footer = self.renderer.reserved_height().saturating_sub(top);
            self.session
                .visible_rect(web.owner)
                .zip(self.options.webview.as_ref())
                .and_then(|(pane, config)| {
                    placement(
                        config,
                        pane,
                        self.renderer.cell_size(),
                        top,
                        (client.0, client.1.saturating_sub(footer)),
                    )
                })
        };
        if let Err(error) = view.place(placement) {
            self.webview_failed(error);
        }
    }

    fn webview_failed(&mut self, error: anyhow::Error) {
        if let Some(web) = &mut self.webview {
            web.view = None;
        }
        let message = format!("WebView2: {error:#}").replace(['\r', '\n'], " ");
        eprintln!("laztty: {message}");
        self.webview_error = Some(message);
        self.invalidate();
    }
}

fn placement(
    config: &GridWebViewConfig,
    pane: PaneRect,
    (cell_width, cell_height): (u32, u32),
    content_top: u32,
    (body_right, body_bottom): (u32, u32),
) -> Option<Placement> {
    let cell_width = u64::from(cell_width);
    let cell_height = u64::from(cell_height);
    let content_top = u64::from(content_top);
    let left = (u64::from(pane.x) + u64::from(config.column)) * cell_width;
    let top = content_top + (u64::from(pane.y) + u64::from(config.row)) * cell_height;
    let right = left + u64::from(config.columns.get()) * cell_width;
    let bottom = top + u64::from(config.rows.get()) * cell_height;
    let pane_right = (u64::from(pane.x) + u64::from(pane.w)) * cell_width;
    let pane_bottom = content_top + (u64::from(pane.y) + u64::from(pane.h)) * cell_height;
    let clipped_right = right.min(pane_right).min(u64::from(body_right));
    let clipped_bottom = bottom.min(pane_bottom).min(u64::from(body_bottom));
    if clipped_right <= left || clipped_bottom <= top {
        return None;
    }
    Some(Placement {
        bounds: RECT {
            left: i32::try_from(left).ok()?,
            top: i32::try_from(top).ok()?,
            right: i32::try_from(right).ok()?,
            bottom: i32::try_from(bottom).ok()?,
        },
        clip: RECT {
            left: 0,
            top: 0,
            right: i32::try_from(clipped_right - left).ok()?,
            bottom: i32::try_from(clipped_bottom - top).ok()?,
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::num::NonZeroU16;

    #[test]
    fn clip_respects_pane_and_body_without_resizing_the_viewport() {
        let config = GridWebViewConfig {
            html: "index.html".into(),
            column: 6,
            row: 2,
            columns: NonZeroU16::new(8).unwrap(),
            rows: NonZeroU16::new(5).unwrap(),
        };
        let pane = PaneRect {
            x: 4,
            y: 2,
            w: 8,
            h: 5,
        };
        let clipped = placement(&config, pane, (10, 20), 1, (185, 125)).unwrap();
        assert_eq!(
            clipped.bounds,
            RECT {
                left: 100,
                top: 81,
                right: 180,
                bottom: 181
            }
        );
        assert_eq!(
            clipped.clip,
            RECT {
                left: 0,
                top: 0,
                right: 20,
                bottom: 44
            }
        );

        let wider = PaneRect {
            w: 14,
            h: 7,
            ..pane
        };
        let restored = placement(&config, wider, (10, 20), 1, (200, 200)).unwrap();
        assert_eq!(restored.bounds, clipped.bounds);
        assert_eq!(
            restored.clip,
            RECT {
                left: 0,
                top: 0,
                right: 80,
                bottom: 100
            }
        );
        assert!(placement(&config, pane, (10, 20), 1, (99, 125)).is_none());
    }
}
