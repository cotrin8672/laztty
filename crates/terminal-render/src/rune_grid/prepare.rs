//! Frame preparation: row caching, Rune layout, tile/sized-text composition, and GPU uploads.

use super::{GridCursors, RuneFont, RuneGrid, tiles};
use crate::GridPlacement;
use laztty_display::Cell;
use rune::render::KIND_GLYPH;
use windows::{Win32::Foundation::E_INVALIDARG, core::Result};

impl RuneGrid {
    pub(crate) fn prepare(
        &mut self,
        font: &mut RuneFont,
        cells: &[Cell],
        cols: u16,
        rows: u16,
        p: GridPlacement,
        cursors: GridCursors<'_>,
    ) -> Result<()> {
        self.prepare_with_stride(font, cells, (cols, rows), p, cursors, 0)
    }

    pub(crate) fn prepare_with_stride(
        &mut self,
        font: &mut RuneFont,
        cells: &[Cell],
        (cols, rows): (u16, u16),
        p: GridPlacement,
        cursors: GridCursors<'_>,
        row_stride: u32,
    ) -> Result<()> {
        if cols == 0 || rows == 0 || cells.len() < usize::from(cols) * usize::from(rows) {
            return Err(E_INVALIDARG.into());
        }
        if self.configure_font {
            font.configure(&mut self.runtime);
            self.configure_font = false;
        }
        let size = font.cell_size();
        font.begin_frame();
        let anchor = super::blink::Anchor::new((cols, rows), size, p, row_stride, cursors);
        self.blink.encoded = false;
        if self.replay(anchor, cells, cursors.active) {
            return Ok(());
        }
        let mut scene = std::mem::take(&mut self.runtime.state);
        let row_change = rune::text::lend(&mut self.runtime.text, || {
            self.rows
                .update(&mut scene, font, cells, cols, rows, cursors)
        });
        self.runtime.state = scene;
        let scene = &mut self.runtime.state;
        let geometry_change =
            (scene.cols, scene.cell, scene.row_stride) != (cols, size, row_stride);
        scene.cols = cols;
        scene.cell = size;
        scene.row_stride = row_stride;
        let pitch = scene.row_pitch();
        // Lay out the entire pane, including the overscan row. Its on-screen
        // origin changes during scrolling and splitting without changing layout.
        self.runtime.set_viewport(
            (
                f32::from(cols) * size.0 as f32,
                f32::from(rows) * pitch as f32,
            ),
            1.,
        );
        self.viewport = p.viewport;
        if row_change || geometry_change {
            self.runtime.invalidate();
        }
        self.runtime.frame(0.);
        let rt = &mut self.runtime;
        // Use Rune's glyph mask coverage directly when compositing terminal text.
        // Its default Chromium correction lightens the edges of light text.
        for item in &mut rt.instances {
            if item.params[1] == KIND_GLYPH {
                item.params[3] = 1.;
            }
        }
        let has_tiles = rt
            .state
            .narrow
            .iter()
            .chain(&rt.state.pinned)
            .any(|row| !row.tiles.is_empty());
        let text = if has_tiles
            || !cursors.sized_text.is_empty()
            || cursors.pane.is_some()
            || p.origin != (0, 0)
        {
            self.frame_text.clone_from(&rt.instances);
            if cursors.pane.is_some() {
                self.pane_tint
                    .apply(&mut self.frame_text, rt, font, cells, cursors);
            }
            if has_tiles {
                let scene = std::mem::take(&mut rt.state);
                tiles::append(
                    &mut self.frame_text,
                    &scene,
                    rt,
                    &mut self.fitted_quads,
                    cursors,
                    &mut self.pane_tint,
                );
                rt.state = scene;
            }
            if !cursors.sized_text.is_empty() {
                tiles::append_sized(
                    &mut self.frame_text,
                    rt,
                    font,
                    cells,
                    &mut self.fitted_quads,
                    cursors,
                    &mut self.pane_tint,
                );
            }
            if p.origin != (0, 0) {
                let (dx, dy) = (p.origin.0 as f32, p.origin.1 as f32);
                for item in &mut self.frame_text {
                    item.rect[0] += dx;
                    item.rect[1] += dy;
                    item.clip[0] += dx;
                    item.clip[1] += dy;
                    item.clip[2] += dx;
                    item.clip[3] += dy;
                }
            }
            &self.frame_text
        } else {
            &rt.instances
        };
        let decorations = self
            .overlays
            .prepare(text, cells, (cols, rows), p, size, cursors);
        self.pipeline
            .upload_images(&self.device, &self.queue, &mut rt.images);
        // The grid owns this renderer exclusively. prepare_lists would discard
        // its run bounds and block flags after every upload, even on a cache hit.
        let lists = [
            self.overlays.backgrounds.as_slice(),
            self.overlays.underlines.as_slice(),
            text.as_slice(),
            self.overlays.top.as_slice(),
        ];
        let count = lists
            .iter()
            .try_fold(0u32, |sum, list| {
                sum.checked_add(u32::try_from(list.len()).ok()?)
            })
            .ok_or(E_INVALIDARG)?;
        self.upload.clear();
        self.upload.reserve(count as usize);
        for list in lists {
            self.upload.extend_from_slice(list);
        }
        self.pipeline.prepare(
            &self.device,
            &self.queue,
            &mut rt.text.atlas,
            &self.upload,
            p.viewport,
        );
        let background_end = self.overlays.backgrounds.len() as u32;
        self.background = 0..background_end;
        self.foreground = background_end..count;
        let cursor_start = count - (self.overlays.top.len() - decorations) as u32;
        self.remember_cursor(anchor, cells, cursors.active, cursor_start, row_change);
        Ok(())
    }
}
