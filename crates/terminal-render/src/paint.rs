//! Renderer paint entrypoints, font/surface reconfiguration, cursor animation, and device recovery.

use crate::{
    CursorAnimation, FrameOverlays, PaneImage, Renderer, ScrolledPane, SplitLayers,
    background::WindowBackground,
    chrome_shapes::ShapeBuffer,
    cursor_animation::{Motion, Target},
    rune_font::RuneFont,
    rune_grid::RuneGrid,
};
use laztty_core::{Cursor, Frame, Rgb};
use std::time::Instant;
use windows::{
    Win32::{
        Foundation::D2DERR_RECREATE_TARGET,
        Graphics::Dxgi::{DXGI_ERROR_DEVICE_REMOVED, DXGI_ERROR_DEVICE_RESET},
    },
    core::Result,
};

impl Renderer {
    fn clear_glyph_caches(&mut self) {
        self.body.clear_cache();
        if let Some(footer) = &mut self.footer {
            footer.clear_cache();
        }
        for pane in &mut self.scrolled {
            pane.clear_cache();
        }
        for slot in &mut self.chrome {
            if let Some(grid) = &mut slot.grid {
                grid.clear_cache();
            }
            slot.prepared = None;
        }
    }

    pub fn set_synthetic_bold(&mut self, enabled: bool) {
        if self.glyphs.synthetic_bold() != enabled {
            self.glyphs.set_synthetic_bold(enabled);
            self.clear_glyph_caches();
        }
    }

    pub fn reconfigure(
        &mut self,
        dpi: u32,
        opacity: f32,
        family: Option<&str>,
        points: f32,
    ) -> Result<()> {
        if !points.is_finite() || points <= 0. || !(0.0..=1.0).contains(&opacity) {
            return Err(windows::Win32::Foundation::E_INVALIDARG.into());
        }
        if dpi != self.glyphs.dpi()
            || family != self.font_family.as_deref()
            || points != self.font_points
        {
            self.glyphs = RuneFont::new(dpi, family, points, self.glyphs.synthetic_bold())?;
            self.font_family = family.map(str::to_owned);
            self.font_points = points;
            self.clear_glyph_caches();
        }
        self.opacity = opacity;
        Ok(())
    }

    pub fn resize(&mut self, width: u32, height: u32, dpi: u32) -> Result<()> {
        if dpi != self.glyphs.dpi() {
            self.glyphs = RuneFont::new(
                dpi,
                self.font_family.as_deref(),
                self.font_points,
                self.glyphs.synthetic_bold(),
            )?;
            self.clear_glyph_caches();
        }
        let size = (width, height);
        if self.size != size {
            self.with_device_recovery(|renderer| renderer.surface.resize(width, height))?;
            self.size = size;
        }
        Ok(())
    }

    pub fn paint(&mut self, frame: &Frame) -> Result<()> {
        self.paint_with_cursor_focus(frame, true)
    }

    pub fn paint_with_cursor_focus(&mut self, frame: &Frame, focused: bool) -> Result<()> {
        self.paint_with_inactive_cursors(frame, focused, &[])
    }

    /// Inactive pane cursors are steady outlines in the same cell grid and GPU batch.
    pub fn paint_with_inactive_cursors(
        &mut self,
        frame: &Frame,
        focused: bool,
        inactive: &[(Cursor, Rgb)],
    ) -> Result<()> {
        self.paint_with_scroll(frame, focused, inactive, &[])
            .map(|_| ())
    }

    pub fn paint_with_scroll(
        &mut self,
        frame: &Frame,
        focused: bool,
        inactive: &[(Cursor, Rgb)],
        scrolled: &[ScrolledPane],
    ) -> Result<bool> {
        self.paint_with_scroll_and_images(frame, focused, inactive, scrolled, &[])
    }

    /// Render graphics in each pane's native back-to-front order within each layer.
    /// The pane clips are disjoint.
    pub fn paint_with_scroll_and_images(
        &mut self,
        frame: &Frame,
        focused: bool,
        inactive: &[(Cursor, Rgb)],
        scrolled: &[ScrolledPane],
        images: &[PaneImage],
    ) -> Result<bool> {
        self.paint_with_animated_cursor(frame, focused, inactive, scrolled, images, None)
    }

    pub fn paint_with_split(
        &mut self,
        frame: &Frame,
        focused: bool,
        inactive: &[(Cursor, Rgb)],
        scrolled: &[ScrolledPane],
        images: &[PaneImage],
        split: SplitLayers<'_>,
    ) -> Result<bool> {
        self.reset_cursor_animation();
        self.with_device_recovery(|renderer| {
            renderer.present_frame(
                frame,
                focused,
                FrameOverlays {
                    inactive,
                    scrolled,
                    images,
                    cursor_position: None,
                    extra_positions: &[],
                    split,
                },
            )
        })
    }

    pub fn cursor_animation_deadline(&self) -> Option<Instant> {
        self.cursor_motion.deadline
    }

    pub fn cursor_animation_due(&mut self, now: Instant) -> bool {
        let deadline = &mut self.cursor_motion.deadline;
        if deadline.is_some_and(|at| at <= now) {
            *deadline = None;
            true
        } else {
            false
        }
    }

    pub fn reset_cursor_animation(&mut self) {
        self.cursor_motion = Motion::default();
    }

    /// Paint the active cursor at a pixel position while the logical caret advances immediately.
    pub fn paint_with_animated_cursor(
        &mut self,
        frame: &Frame,
        focused: bool,
        inactive: &[(Cursor, Rgb)],
        scrolled: &[ScrolledPane],
        images: &[PaneImage],
        animation: Option<CursorAnimation>,
    ) -> Result<bool> {
        let now = Instant::now();
        let animation = animation.filter(|_| focused);
        let motion = animation.as_ref().and_then(|animation| {
            let pane = self
                .pane_focus
                .as_ref()
                .map_or([0, 0, frame.cols, frame.rows], |focus| focus.active);
            let placement = self.grid_placement();
            let cells = self.cell_size();
            let (frame, placement) = scrolled
                .iter()
                .find(|scrolled| scrolled.active)
                .map_or((frame, placement), |scrolled| {
                    (&scrolled.frame, scrolled.placement(placement, cells))
                });
            let target = Target::new(animation, frame, pane, placement, cells)?;
            Some(
                self.cursor_motion
                    .sample(target, now, animation.frame_interval),
            )
        });
        let cursor_position = motion.as_ref().and_then(Motion::position);
        let extra_positions = motion
            .as_ref()
            .and_then(Motion::extra_positions)
            .unwrap_or(&[]);
        let presented = self.with_device_recovery(|renderer| {
            renderer.present_frame(
                frame,
                focused,
                FrameOverlays {
                    inactive,
                    scrolled,
                    images,
                    cursor_position,
                    extra_positions,
                    split: SplitLayers::default(),
                },
            )
        })?;
        if presented {
            self.cursor_motion = motion.unwrap_or_default();
        } else if let Some(animation) = animation.as_ref().filter(|_| motion.is_some()) {
            self.cursor_motion
                .retry_present(now, animation.frame_interval);
        } else {
            self.reset_cursor_animation();
        }
        Ok(presented)
    }

    /// Release cached image textures when a pane is removed.
    pub fn forget_pane_images(&mut self, pane_id: u64) {
        if let Some(images) = &mut self.images {
            images.forget_pane(pane_id);
        }
    }

    pub(crate) fn with_device_recovery<T>(
        &mut self,
        mut operation: impl FnMut(&mut Self) -> Result<T>,
    ) -> Result<T> {
        match operation(self) {
            Err(error) if Self::device_lost(&error) => {
                self.rebuild()?;
                operation(self)
            }
            result => result,
        }
    }

    fn device_lost(error: &windows::core::Error) -> bool {
        matches!(
            error.code(),
            DXGI_ERROR_DEVICE_REMOVED | DXGI_ERROR_DEVICE_RESET | D2DERR_RECREATE_TARGET
        )
    }

    fn rebuild(&mut self) -> Result<()> {
        self.background = WindowBackground::default();
        self.images = None;
        self.cards = None;
        self.surface.rebuild()?;
        *self.body = RuneGrid::new(
            &self.surface.device,
            &self.surface.queue,
            self.surface.format,
        );
        self.footer = None;
        self.scrolled.clear();
        self.chrome_shapes = None;
        for slot in &mut self.chrome {
            slot.grid = None;
            slot.shape_buffer = ShapeBuffer::default();
            slot.prepared = None;
            slot.shapes_prepared = None;
        }
        self.scrolled_before_split = None;
        Ok(())
    }
}
