use super::{
    FrameOverlays, GridPlacement, PaneFocus, Renderer,
    background::BackgroundStyle,
    images::ImageRenderer,
    sugar_grid::{self, GridCursor, GridCursors, SugarGrid},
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
        let style = self.background_style(frame);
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
        self.render_with_cursors(frame, focused, &target, default_bg.as_ref(), overlays)?;
        self.surface.present(output, background)?;
        if default_bg.is_some() {
            self.background
                .remember(style, self.pane_focus.as_ref(), splitting);
        }
        self.commit_composition()?;
        Ok(true)
    }

    #[cfg(test)]
    pub(super) fn render_to(
        &mut self,
        frame: &Frame,
        focused: bool,
        view: &wgpu::TextureView,
    ) -> Result<()> {
        self.render_with_cursors(frame, focused, view, None, FrameOverlays::default())
    }

    fn background_style(&self, frame: &Frame) -> BackgroundStyle {
        BackgroundStyle {
            color: frame.default_bg,
            opacity: self.opacity,
            placement: self.grid_placement(),
            grid_size: (frame.cols, frame.rows),
            cell_size: self.cell_size(),
        }
    }

    pub(super) fn render_with_cursors(
        &mut self,
        frame: &Frame,
        focused: bool,
        view: &wgpu::TextureView,
        default_bg: Option<&wgpu::TextureView>,
        FrameOverlays {
            inactive,
            scrolled,
            images,
            cursor_position,
            split,
        }: FrameOverlays<'_>,
    ) -> Result<()> {
        let style = self.background_style(frame);
        let layered = self.surface.has_background();
        if !images.is_empty() {
            self.images.get_or_insert_with(|| {
                ImageRenderer::new(&self.surface.device, self.surface.format)
            });
        }
        let images = self.images.as_mut().and_then(|renderer| {
            renderer.prepare(&self.surface.device, &self.surface.queue, self.size, images);
            renderer.has_draws().then_some(&*renderer)
        });
        let images_under_bg = images.is_some_and(ImageRenderer::draws_below_background);
        let splitting = !split.backgrounds.is_empty();
        let pane_opacity = if layered || images_under_bg || splitting {
            0.
        } else {
            self.opacity
        };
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
                inactive,
                caret: frame.input_position,
                selection: &frame.selection,
                pane: self.pane_focus.as_ref().map(|focus| sugar_grid::GridPane {
                    focus,
                    opacity: pane_opacity,
                }),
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
            self.scrolled.push(SugarGrid::new(
                &self.surface.device,
                &self.surface.queue,
                self.surface.format,
            ));
        }
        let positioned = scrolled
            .iter()
            .filter_map(|pane| {
                let [x, y, cols, rows] = pane.rect;
                let mut placement = style.placement.at_cell((x, y), (cw, ch));
                let clip = placement.clip_grid((cols, rows), (cw, ch))?;
                placement.origin.1 += pane.offset as i32 - ch as i32;
                Some((placement, clip, pane.active, &pane.frame))
            })
            .chain(split.panes.iter().map(|pane| {
                let placement = GridPlacement {
                    origin: pane.origin,
                    ..style.placement
                };
                (placement, pane.clip, pane.active, &pane.frame)
            }));
        for (grid, (placement, _, active, frame)) in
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
                    caret: frame.input_position,
                    selection: &frame.selection,
                    pane: Some(sugar_grid::GridPane {
                        focus: &focus,
                        opacity: 0.,
                    }),
                    ..GridCursors::default()
                },
            )?;
        }
        if let Some(row) = self.status_line.as_mut().filter(|row| !row.is_empty()) {
            let footer = self.footer.get_or_insert_with(|| {
                SugarGrid::new(
                    &self.surface.device,
                    &self.surface.queue,
                    self.surface.format,
                )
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
            self.background.draw(
                &mut pass,
                &self.surface,
                style,
                self.pane_focus.as_ref(),
                split,
            );
        }
        {
            let clear = if layered {
                wgpu::Color::TRANSPARENT
            } else {
                style.clear_color()
            };
            let mut pass = color_pass(&mut encoder, "terminal cells", view, clear);
            if !layered && (images_under_bg || splitting) {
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
            if images_under_bg || splitting {
                self.body.draw_background_over(&mut pass, None);
            } else {
                self.body.draw_background(&mut pass);
            }
            let clips = positioned.map(|(_, clip, _, _)| clip);
            for (grid, clip) in self.scrolled.iter_mut().zip(clips.clone()) {
                grid.draw_background_over(&mut pass, Some(clip));
            }
            if let Some(images) = images {
                images.draw(&mut pass, self.size, ImageLayer::BelowText);
            }
            self.body.draw_text(&mut pass, None);
            for (grid, clip) in self.scrolled.iter_mut().zip(clips) {
                grid.draw_text(&mut pass, Some(clip));
            }
            if let Some(images) = images {
                images.draw(&mut pass, self.size, ImageLayer::AboveText);
            }
            if let Some(footer) = &mut self.footer {
                footer.draw(&mut pass);
            }
        }
        self.surface.queue.submit([encoder.finish()]);
        Ok(())
    }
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
