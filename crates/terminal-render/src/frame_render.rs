use super::{
    ChromeSlot, FrameOverlays, GridPlacement, PaneFocus, PaneImage, Renderer, SplitLayers,
    background::BackgroundStyle,
    chrome_shapes::ShapePipeline,
    images::ImageRenderer,
    pane_cards::{CardStyle, PaneCards},
    rune_grid::{GridCursor, GridCursors, GridPane, RuneGrid},
};
use laztty_core::{Frame, ImageLayer};
use windows::core::Result;

struct CellsPassContext<'a> {
    style: BackgroundStyle,
    clear: wgpu::Color,
    layered: bool,
    has_images: bool,
    overlay_clips: &'a [[u32; 4]],
    split: SplitLayers<'a>,
}

impl Renderer {
    pub(super) fn present_frame(
        &mut self,
        frame: &Frame,
        focused: bool,
        overlays: FrameOverlays<'_>,
    ) -> Result<bool> {
        let Some(output) = self.surface.acquire()? else {
            return Ok(false);
        };
        let style = self.background_style(frame, focused);
        let splitting = !overlays.split.backgrounds.is_empty();
        let background = if self.surface.has_background()
            && (self.surface.background_needs_paint()
                || self
                    .background
                    .needs_paint(style, self.pane_focus.as_ref(), splitting))
        {
            let Some(output) = self.surface.acquire_background()? else {
                return Ok(false);
            };
            Some(output)
        } else {
            None
        };
        let target = output.texture().create_view(&Default::default());
        let default_bg = background
            .as_ref()
            .map(|output| output.texture().create_view(&Default::default()));
        let encoder = self.render_with_style(
            frame,
            style,
            focused,
            &target,
            default_bg.as_ref(),
            overlays,
        )?;
        if !self.surface.present(output, background, encoder)? {
            return Ok(false);
        }
        if default_bg.is_some() {
            self.background
                .remember(style, self.pane_focus.as_ref(), splitting);
        }
        self.commit_composition()?;
        Ok(true)
    }

    #[cfg(all(test, feature = "gpu-audit"))]
    pub(super) fn render_to(
        &mut self,
        frame: &Frame,
        focused: bool,
        view: &wgpu::TextureView,
    ) -> Result<()> {
        self.render_with_cursors(frame, focused, view, None, FrameOverlays::default())
    }

    fn background_style(&self, frame: &Frame, focused: bool) -> BackgroundStyle {
        BackgroundStyle {
            color: frame.default_bg,
            opacity: self.opacity,
            placement: self.grid_placement(),
            grid_size: (frame.cols, frame.rows),
            cell_size: self.cell_size(),
            chrome_overlay: self.chrome_overlay,
            cards: self.pane_cards_enabled.then(|| CardStyle {
                dpi: self.glyphs.dpi(),
                glow: focused.then_some(self.pane_focus_glow),
                inset: self.card_inset(),
                bottom: self
                    .size
                    .1
                    .saturating_sub(u32::from(self.status_line.is_some()) * self.cell_size().1),
                chrome_overlay: self.chrome_overlay,
            }),
        }
    }

    #[cfg(all(test, feature = "gpu-audit"))]
    pub(super) fn render_with_cursors(
        &mut self,
        frame: &Frame,
        focused: bool,
        view: &wgpu::TextureView,
        default_bg: Option<&wgpu::TextureView>,
        overlays: FrameOverlays<'_>,
    ) -> Result<()> {
        let style = self.background_style(frame, focused);
        let encoder = self.render_with_style(frame, style, focused, view, default_bg, overlays)?;
        self.surface.queue.submit([encoder.finish()]);
        Ok(())
    }

    fn render_with_style(
        &mut self,
        frame: &Frame,
        style: BackgroundStyle,
        focused: bool,
        view: &wgpu::TextureView,
        default_bg: Option<&wgpu::TextureView>,
        overlays: FrameOverlays<'_>,
    ) -> Result<wgpu::CommandEncoder> {
        let layered = self.surface.has_background();
        let clear = if layered {
            wgpu::Color::TRANSPARENT
        } else {
            style.clear_color()
        };

        self.sync_fading_image_pane(overlays.split.fading.map(|fade| fade.pane));
        self.prepare_cards(style, overlays.split);
        let has_images = self.prepare_images(overlays.images);
        self.prepare_body(frame, style.placement, focused, &overlays)?;
        let overlay_clips = self.prepare_overlay_panes(style, focused, &overlays)?;
        self.prepare_footer(style.cell_size)?;
        self.prepare_chrome(clear)?;

        let mut encoder = self
            .surface
            .device
            .create_command_encoder(&Default::default());
        if let Some(bg_view) = default_bg {
            self.encode_background_pass(&mut encoder, bg_view, style, overlays.split);
        }
        let pass_ctx = CellsPassContext {
            style,
            clear,
            layered,
            has_images,
            overlay_clips: &overlay_clips,
            split: overlays.split,
        };
        self.encode_cells_pass(&mut encoder, view, &pass_ctx);
        if style.cards.is_some() {
            self.encode_cards_composite_pass(&mut encoder, view, clear, layered);
        }
        Ok(encoder)
    }

    fn sync_fading_image_pane(&mut self, fading: Option<u64>) {
        if self.fading_image_pane != fading {
            if let Some(pane) = self.fading_image_pane {
                self.forget_pane_images(pane);
            }
            self.fading_image_pane = fading;
        }
    }

    fn prepare_cards(&mut self, style: BackgroundStyle, split: SplitLayers<'_>) {
        let Some(card_style) = style.cards else {
            return;
        };
        let cards = self
            .cards
            .get_or_insert_with(|| Box::new(PaneCards::new(&self.surface)));
        cards.prepare(
            &self.surface,
            style,
            card_style,
            self.pane_focus.as_ref(),
            split,
        );
    }

    fn prepare_images(&mut self, images: &[PaneImage]) -> bool {
        if !images.is_empty() {
            self.images.get_or_insert_with(|| {
                Box::new(ImageRenderer::new(
                    &self.surface.device,
                    self.surface.format,
                ))
            });
        }
        self.images.as_deref_mut().is_some_and(|renderer| {
            renderer.prepare(&self.surface.device, &self.surface.queue, self.size, images);
            renderer.has_draws()
        })
    }

    fn prepare_body(
        &mut self,
        frame: &Frame,
        placement: GridPlacement,
        focused: bool,
        overlays: &FrameOverlays<'_>,
    ) -> Result<()> {
        let cursor = frame.cursor.as_ref().map(|cursor| GridCursor {
            cursor: *cursor,
            foreground: frame.cursor_fg,
            background: frame.cursor_bg,
            border: frame.cursor_border,
            focused,
        });
        self.body.prepare(
            &mut self.glyphs,
            &frame.cells,
            frame.cols,
            frame.rows,
            placement,
            GridCursors {
                active: cursor,
                active_position: overlays.cursor_position,
                extra: &frame.extra_cursors,
                extra_positions: overlays.extra_positions,
                extra_focused: focused,
                inactive: overlays.inactive,
                caret: frame.input_position,
                selection: &frame.selection,
                sized_text: &frame.sized_text,
                pane: self.pane_focus.as_ref().map(|focus| GridPane { focus }),
            },
        )
    }

    fn prepare_overlay_panes(
        &mut self,
        style: BackgroundStyle,
        focused: bool,
        overlays: &FrameOverlays<'_>,
    ) -> Result<Vec<[u32; 4]>> {
        let (cw, ch) = style.cell_size;
        let splitting = !overlays.split.backgrounds.is_empty();
        let visible_panes = self
            .pane_focus
            .as_ref()
            .map_or(1, |focus| focus.backgrounds.len());
        let overlay_count = overlays.scrolled.len() + overlays.split.panes.len();
        let keep = if splitting {
            self.scrolled_before_split
                .get_or_insert(self.scrolled.len());
            visible_panes
        } else {
            self.scrolled_before_split
                .take()
                .unwrap_or(visible_panes)
                .min(visible_panes)
        };
        self.scrolled.truncate(keep.max(overlay_count));
        while self.scrolled.len() < overlay_count {
            self.scrolled.push(RuneGrid::new(
                &self.surface.device,
                &self.surface.queue,
                self.surface.format,
            ));
        }

        let positioned = overlays
            .scrolled
            .iter()
            .filter_map(|pane| {
                let [x, y, cols, rows] = pane.rect;
                let base = style.placement.at_cell((x, y), (cw, ch));
                let clip = base.clip_grid((cols, rows), (cw, ch))?;
                let placement = pane.placement(style.placement, (cw, ch));
                let cursor = if pane.active {
                    pane.cursor_position.or(overlays.cursor_position)
                } else {
                    None
                };
                Some((placement, clip, pane.active, cursor, &pane.frame))
            })
            .chain(overlays.split.panes.iter().map(|pane| {
                let placement = GridPlacement {
                    origin: pane.origin,
                    ..style.placement
                };
                (placement, pane.clip, pane.active, None, &pane.frame)
            }));

        let mut clips = Vec::with_capacity(overlay_count);
        for (grid, (placement, clip, active, cursor_position, frame)) in
            self.scrolled.iter_mut().zip(positioned)
        {
            let focus = PaneFocus {
                active: [
                    0,
                    0,
                    u16::from(active) * frame.cols,
                    u16::from(active) * frame.rows,
                ],
                dividers: Vec::new(),
                backgrounds: Vec::new(),
            };
            grid.prepare(
                &mut self.glyphs,
                &frame.cells,
                frame.cols,
                frame.rows,
                placement,
                GridCursors {
                    active: frame.cursor.map(|cursor| GridCursor {
                        cursor,
                        foreground: frame.cursor_fg,
                        background: frame.cursor_bg,
                        border: frame.cursor_border,
                        focused: active && focused,
                    }),
                    active_position: cursor_position,
                    extra: &frame.extra_cursors,
                    extra_focused: active && focused,
                    caret: frame.input_position,
                    selection: &frame.selection,
                    sized_text: &frame.sized_text,
                    pane: Some(GridPane { focus: &focus }),
                    ..GridCursors::default()
                },
            )?;
            clips.push(clip);
        }
        Ok(clips)
    }

    fn prepare_footer(&mut self, cell_size: (u32, u32)) -> Result<()> {
        let (cw, ch) = cell_size;
        let Some(row) = self.status_line.as_mut().filter(|row| !row.is_empty()) else {
            self.footer = None;
            return Ok(());
        };
        let footer = self.footer.get_or_insert_with(|| {
            Box::new(RuneGrid::new(
                &self.surface.device,
                &self.surface.queue,
                self.surface.format,
            ))
        });
        // Paint the status background through the final partial column.
        let cols = self.size.0.div_ceil(cw).min(u32::from(u16::MAX)) as u16;
        let original_len = row.len();
        if let Some(last) = row.last().filter(|_| original_len < usize::from(cols)) {
            let mut fill = last.clone();
            fill.text.clear();
            fill.underline = None;
            fill.strikeout = false;
            fill.wide = false;
            fill.wide_spacer = false;
            row.resize(usize::from(cols), fill);
        }
        let result = footer.prepare(
            &mut self.glyphs,
            row,
            cols,
            1,
            GridPlacement {
                viewport: self.size,
                origin: (0, self.size.1.saturating_sub(ch) as i32),
            },
            GridCursors::default(),
        );
        row.truncate(original_len);
        result
    }

    fn prepare_chrome(&mut self, clear: wgpu::Color) -> Result<()> {
        let backdrop = [
            clear.r as f32,
            clear.g as f32,
            clear.b as f32,
            clear.a as f32,
        ];
        let backdrop_bits = backdrop.map(f32::to_bits);
        for slot in &mut self.chrome {
            let Some(placement) = slot.placement else {
                continue;
            };
            let key = (placement.origin, self.size);
            let shape_key = (placement.origin, self.size, backdrop_bits);
            if slot.shapes_prepared != Some(shape_key) {
                if !slot.shapes.is_empty() {
                    self.chrome_shapes
                        .get_or_insert_with(|| ShapePipeline::new(&self.surface));
                }
                slot.shape_buffer.upload(
                    &self.surface,
                    &slot.shapes,
                    placement.origin,
                    self.size,
                    backdrop,
                );
                slot.shapes_prepared = Some(shape_key);
            }
            if let Some(cells) = &slot.cells
                && slot.prepared != Some(key)
            {
                let grid = slot.grid.get_or_insert_with(|| {
                    Box::new(RuneGrid::new(
                        &self.surface.device,
                        &self.surface.queue,
                        self.surface.format,
                    ))
                });
                let origin = (
                    placement.origin.0 + cells.offset.0,
                    placement.origin.1 + cells.offset.1,
                );
                grid.prepare_with_stride(
                    &mut self.glyphs,
                    &cells.cells,
                    (cells.cols, cells.rows),
                    GridPlacement {
                        viewport: self.size,
                        origin,
                    },
                    GridCursors::default(),
                    cells.row_stride,
                )?;
                slot.prepared = Some(key);
            }
        }
        Ok(())
    }

    fn encode_background_pass(
        &mut self,
        encoder: &mut wgpu::CommandEncoder,
        view: &wgpu::TextureView,
        style: BackgroundStyle,
        split: SplitLayers<'_>,
    ) {
        let mut pass = color_pass(
            encoder,
            "terminal default background",
            view,
            style.clear_color(),
        );
        if let Some(cards) = style.cards.and(self.cards.as_deref()) {
            cards.draw_backdrop(&mut pass);
        } else {
            self.background.draw(
                &mut pass,
                &self.surface,
                style,
                self.pane_focus.as_ref(),
                split,
            );
        }
    }

    fn encode_cells_pass(
        &mut self,
        encoder: &mut wgpu::CommandEncoder,
        view: &wgpu::TextureView,
        ctx: &CellsPassContext<'_>,
    ) {
        let ch = ctx.style.cell_size.1;
        // Terminal text stops at the footer.
        let body_clip = [
            0,
            0,
            self.size.0,
            self.size
                .1
                .saturating_sub(u32::from(self.status_line.is_some()) * ch),
        ];
        let cards = ctx.style.cards.and(self.cards.as_deref());
        let images = ctx.has_images.then_some(self.images.as_deref()).flatten();
        let images_under_bg = images.is_some_and(ImageRenderer::draws_below_background);
        // A transparent intermediate preserves explicit fills while clipping every
        // terminal layer together, including images and positioned pane snapshots.
        let (target, ink_clear) = cards.map_or((view, ctx.clear), |cards| {
            (cards.ink_view(), wgpu::Color::TRANSPARENT)
        });
        let mut pass = color_pass(encoder, "terminal cells", target, ink_clear);
        if !ctx.layered && cards.is_none() {
            self.background.draw(
                &mut pass,
                &self.surface,
                ctx.style,
                self.pane_focus.as_ref(),
                ctx.split,
            );
        }
        if let Some(images) = images.filter(|_| images_under_bg) {
            images.draw(&mut pass, self.size, ImageLayer::BelowBackground);
        }
        self.body.draw_background_over(&mut pass, Some(body_clip));
        for (grid, &clip) in self.scrolled.iter_mut().zip(ctx.overlay_clips) {
            grid.draw_background_over(&mut pass, Some(intersect(clip, body_clip)));
        }
        if let Some(images) = images {
            images.draw(&mut pass, self.size, ImageLayer::BelowText);
        }
        self.body.draw_text(&mut pass, Some(body_clip));
        for (grid, &clip) in self.scrolled.iter_mut().zip(ctx.overlay_clips) {
            grid.draw_text(&mut pass, Some(intersect(clip, body_clip)));
        }
        if cards.is_some() && !ctx.split.dividers.is_empty() {
            self.background
                .draw_dividers(&mut pass, &self.surface, ctx.style, ctx.split);
        }
        if let Some(images) = images {
            images.draw(&mut pass, self.size, ImageLayer::AboveText);
        }
        if cards.is_none() {
            draw_chrome(
                &mut self.chrome,
                self.chrome_shapes.as_ref(),
                self.size,
                &mut pass,
            );
            if let Some(footer) = &mut self.footer {
                footer.draw(&mut pass);
            }
        }
    }

    fn encode_cards_composite_pass(
        &mut self,
        encoder: &mut wgpu::CommandEncoder,
        view: &wgpu::TextureView,
        clear: wgpu::Color,
        layered: bool,
    ) {
        let Some(cards) = self.cards.as_deref() else {
            return;
        };
        let mut pass = color_pass(encoder, "terminal pane cards", view, clear);
        cards.draw_content(&mut pass, layered);
        draw_chrome(
            &mut self.chrome,
            self.chrome_shapes.as_ref(),
            self.size,
            &mut pass,
        );
        if let Some(footer) = &mut self.footer {
            footer.draw(&mut pass);
        }
    }
}

fn draw_chrome(
    slots: &mut [ChromeSlot],
    shapes: Option<&ShapePipeline>,
    viewport: (u32, u32),
    pass: &mut wgpu::RenderPass<'_>,
) {
    for slot in slots {
        let Some(placement) = slot.placement else {
            continue;
        };
        if let (Some(pipeline), Some(_)) = (shapes, slot.shapes_prepared) {
            slot.shape_buffer
                .draw(pipeline, pass, fit_clip(placement.clip, viewport));
        }
        if let (Some(grid), Some(_)) = (&mut slot.grid, slot.prepared) {
            grid.draw_background_over(pass, Some(placement.clip));
            grid.draw_text(pass, Some(placement.clip));
        }
    }
}

fn fit_clip(clip: [u32; 4], viewport: (u32, u32)) -> [u32; 4] {
    let [x, y, w, h] = clip;
    let x = x.min(viewport.0);
    let y = y.min(viewport.1);
    [x, y, w.min(viewport.0 - x), h.min(viewport.1 - y)]
}

/// Overlap of two x, y, width, height rectangles.
fn intersect(a: [u32; 4], b: [u32; 4]) -> [u32; 4] {
    let left = a[0].max(b[0]);
    let top = a[1].max(b[1]);
    let right = (a[0] + a[2]).min(b[0] + b[2]);
    let bottom = (a[1] + a[3]).min(b[1] + b[3]);
    [
        left,
        top,
        right.saturating_sub(left),
        bottom.saturating_sub(top),
    ]
}

fn color_pass<'a>(
    encoder: &'a mut wgpu::CommandEncoder,
    label: &str,
    view: &wgpu::TextureView,
    clear: wgpu::Color,
) -> wgpu::RenderPass<'a> {
    encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
        label: Some(label),
        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
            view,
            depth_slice: None,
            resolve_target: None,
            ops: wgpu::Operations {
                load: wgpu::LoadOp::Clear(clear),
                store: wgpu::StoreOp::Store,
            },
        })],
        ..Default::default()
    })
}
