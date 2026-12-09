use super::{PanePixels, SplitFrame};
use laztty_core::{Frame, Rgb};
use laztty_render::{
    PositionedBackground, PositionedDivider, PositionedPane, ScrolledPane, SplitLayers,
};

#[derive(Default)]
pub(super) struct SplitPaint {
    pub(super) panes: Vec<PositionedPane>,
    pub(super) backgrounds: Vec<PositionedBackground>,
    dividers: Vec<PositionedDivider>,
    pub(super) active: Option<usize>,
    pub(super) fading: Option<laztty_render::PaneFade>,
}

impl SplitPaint {
    pub(super) fn layers(&self) -> SplitLayers<'_> {
        SplitLayers {
            panes: &self.panes,
            backgrounds: &self.backgrounds,
            dividers: &self.dividers,
            fading: self.fading,
        }
    }

    pub(super) fn push_pane(
        &mut self,
        frame: &mut Frame,
        scrolling: Option<ScrolledPane>,
        geometry: PanePixels,
        active: bool,
        cell_height: u32,
    ) {
        // Retain the stitched grid's metadata and occupancy. Draw this pane's pixels separately.
        let cells = std::mem::take(&mut frame.cells);
        let selection = std::mem::take(&mut frame.selection);
        let command_results = std::mem::take(&mut frame.command_results);
        let cursor = frame.cursor.take();
        let extra_cursors = std::mem::take(&mut frame.extra_cursors);
        let input_position = frame.input_position.take();
        let Some(clip) = geometry.clip else { return };
        let (mut origin, color) = (geometry.origin, frame.default_bg);
        let frame = if let Some(scrolled) = scrolling {
            origin.1 += scrolled.offset as i32 - cell_height as i32;
            scrolled.frame
        } else {
            Frame {
                cells,
                selection,
                command_results,
                cursor,
                extra_cursors,
                input_position,
                ..frame.clone()
            }
        };
        self.backgrounds.push(PositionedBackground {
            clip,
            color,
            active,
        });
        if active {
            self.active = Some(self.panes.len());
        }
        self.panes.push(PositionedPane {
            origin,
            clip,
            active,
            frame,
        });
    }

    pub(super) fn push_dividers(&mut self, split: &SplitFrame, background: Rgb, color: Rgb) {
        for divider in split.dividers() {
            let Some(clip) = divider.pixels.clip else {
                continue;
            };
            self.backgrounds.push(PositionedBackground {
                clip,
                color: background,
                active: true,
            });
            self.dividers.push(PositionedDivider {
                origin: divider.pixels.origin,
                clip: divider.stroke_clip,
                vertical: divider.vertical,
                color,
            });
        }
    }
}
