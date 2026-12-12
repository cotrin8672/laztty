use super::{
    ChromeSlot, FrameOverlays, GridPlacement, PaneFocus, Renderer,
    background::BackgroundStyle,
    chrome_shapes::ShapePipeline,
    images::ImageRenderer,
    pane_cards::{CardStyle, PaneCards},
    rune_grid::{GridCursor, GridCursors, GridPane, RuneGrid},
};
use laztty_core::{Frame, ImageLayer};
use windows::core::Result;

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
        self.render_with_style(
            frame,
            style,
            focused,
            &target,
            default_bg.as_ref(),
            overlays,
        )?;
        self.surface.present(output, background)?;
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
        self.render_with_style(frame, style, focused, view, default_bg, overlays)
    }

    fn render_with_style(
        &mut self,
        frame: &Frame,
        style: BackgroundStyle,
        focused: bool,
        view: &wgpu::TextureView,
        default_bg: Option<&wgpu::TextureView>,
        FrameOverlays {
            inactive,
            scrolled,
            images,
            cursor_position,
            extra_positions,
            split,
        }: FrameOverlays<'_>,
    ) -> Result<()> {
        let layered = self.surface.has_background();
        let fading = split.fading.map(|fade| fade.pane);
        if self.fading_image_pane != fading {
            if let Some(pane) = self.fading_image_pane {
                self.forget_pane_images(pane);
            }
            self.fading_image_pane = fading;
        }
        let cards = style.cards.map(|card_style| {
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
            &**cards
        });
        if !images.is_empty() {
            self.images.get_or_insert_with(|| {
                Box::new(ImageRenderer::new(
                    &self.surface.device,
                    self.surface.format,
                ))
            });
        }
        let images = self.images.as_deref_mut().and_then(|renderer| {
            renderer.prepare(&self.surface.device, &self.surface.queue, self.size, images);
            renderer.has_draws().then_some(&*renderer)
        });
        let images_under_bg = images.is_some_and(ImageRenderer::draws_below_background);
        let splitting = !split.backgrounds.is_empty();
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
            style.placement,
            GridCursors {
                active: cursor,
                active_position: cursor_position,
                extra: &frame.extra_cursors,
                extra_positions,
                extra_focused: focused,
                inactive,
                caret: frame.input_position,
                selection: &frame.selection,
                sized_text: &frame.sized_text,
                pane: self.pane_focus.as_ref().map(|focus| GridPane { focus }),
            },
        )?;
        let (cw, ch) = style.cell_size;
        let visible_panes = self
            .pane_focus
            .as_ref()
            .map_or(1, |focus| focus.backgrounds.len());
        let overlay_count = scrolled.len() + split.panes.len();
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
        let positioned = scrolled
            .iter()
            .filter_map(|pane| {
                let [x, y, cols, rows] = pane.rect;
                let base = style.placement.at_cell((x, y), (cw, ch));
                let clip = base.clip_grid((cols, rows), (cw, ch))?;
                let placement = pane.placement(style.placement, (cw, ch));
                let cursor = if pane.active {
                    pane.cursor_position.or(cursor_position)
                } else {
                    None
                };
                Some((placement, clip, pane.active, cursor, &pane.frame))
            })
            .chain(split.panes.iter().map(|pane| {
                let placement = GridPlacement {
                    origin: pane.origin,
                    ..style.placement
                };
                (placement, pane.clip, pane.active, None, &pane.frame)
            }));
        for (grid, (placement, _, active, cursor_position, frame)) in
            self.scrolled.iter_mut().zip(positioned.clone())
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
        }
        if let Some(row) = self.status_line.as_mut().filter(|row| !row.is_empty()) {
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
            result?;
        } else {
            self.footer = None;
        }
        let clear = if layered {
            wgpu::Color::TRANSPARENT
        } else {
            style.clear_color()
        };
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
        // Terminal text stops at the footer.
        let body_clip = [
            0,
            0,
            self.size.0,
            self.size
                .1
                .saturating_sub(u32::from(self.status_line.is_some()) * ch),
        ];
        let mut encoder = self
            .surface
            .device
            .create_command_encoder(&Default::default());
        if let Some(view) = default_bg {
            let mut pass = color_pass(
                &mut encoder,
                "terminal default background",
                view,
                style.clear_color(),
            );
            if let Some(cards) = cards {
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
        {
            // A transparent intermediate preserves explicit fills while clipping every
            // terminal layer together, including images and positioned pane snapshots.
            let (target, ink_clear) = cards.map_or((view, clear), |cards| {
                (cards.ink_view(), wgpu::Color::TRANSPARENT)
            });
            let mut pass = color_pass(&mut encoder, "terminal cells", target, ink_clear);
            if !layered && cards.is_none() {
                self.background.draw(
                    &mut pass,
                    &self.surface,
                    style,
                    self.pane_focus.as_ref(),
                    split,
                );
            }
            if let Some(images) = images.filter(|_| images_under_bg) {
                images.draw(&mut pass, self.size, ImageLayer::BelowBackground);
            }
            self.body.draw_background_over(&mut pass, Some(body_clip));
            let clips = positioned.map(|(_, clip, _, _, _)| intersect(clip, body_clip));
            for (grid, clip) in self.scrolled.iter_mut().zip(clips.clone()) {
                grid.draw_background_over(&mut pass, Some(clip));
            }
            if let Some(images) = images {
                images.draw(&mut pass, self.size, ImageLayer::BelowText);
            }
            self.body.draw_text(&mut pass, Some(body_clip));
            for (grid, clip) in self.scrolled.iter_mut().zip(clips) {
                grid.draw_text(&mut pass, Some(clip));
            }
            if cards.is_some() && !split.dividers.is_empty() {
                self.background
                    .draw_dividers(&mut pass, &self.surface, style, split);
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
        if let Some(cards) = cards {
            let mut pass = color_pass(&mut encoder, "terminal pane cards", view, clear);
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
        self.surface.queue.submit([encoder.finish()]);
        Ok(())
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
