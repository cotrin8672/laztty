use super::PanePixels;
use laztty_render::PaneImage;
use laztty_session::PaneId;
use laztty_terminal_api::ImagePlacement;
use std::time::Instant;

#[derive(Default)]
pub(super) struct ComposedImages {
    pub(super) placements: Vec<PaneImage>,
    pub(super) next_frame: Option<Instant>,
}

impl ComposedImages {
    pub(super) fn append_pane(
        &mut self,
        pixels: PanePixels,
        cell_size: (u32, u32),
        pane_id: PaneId,
        scroll: u32,
        images: Vec<ImagePlacement>,
        deadline: Option<Instant>,
    ) {
        if images.is_empty() {
            return;
        }
        let Some(clip) = pixels.clip else {
            return;
        };
        let clip = clip.as_array();
        let [left, top, width, height] = clip.map(i64::from);
        let (right, bottom) = (left + width, top + height);
        let previous = self.placements.len();
        self.placements
            .extend(images.into_iter().filter_map(|placement| {
                // Native row -1 is already the preceding row. Move the image
                // by the same phase as the cells and WebViews.
                let x =
                    i64::from(pixels.origin.0) + i64::from(placement.col) * i64::from(cell_size.0);
                let y =
                    i64::from(pixels.origin.1) + i64::from(placement.row) * i64::from(cell_size.1);
                let origin = (
                    x + i64::from(placement.offset[0]),
                    y + i64::from(placement.offset[1]) + i64::from(scroll),
                );
                let [w, h] = placement.size.map(i64::from);
                let visible = w > 0
                    && h > 0
                    && origin.0 < right
                    && origin.0 + w > left
                    && origin.1 < bottom
                    && origin.1 + h > top;
                visible.then_some(PaneImage {
                    pane_id,
                    placement,
                    origin,
                    clip,
                })
            }));
        if self.placements.len() > previous {
            self.next_frame = [self.next_frame, deadline].into_iter().flatten().min();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use laztty_render::GridPlacement;
    use laztty_session::{PanePlacement, PaneRect};
    use laztty_terminal_api::{Image, ImageLayer};
    use std::{sync::Arc, time::Duration};

    fn image(col: i32, row: i32) -> ImagePlacement {
        ImagePlacement {
            image: Image {
                id: 17,
                generation: 1,
                width: 1,
                height: 1,
                rgba: Arc::from([255, 0, 0, 255]),
            },
            layer: ImageLayer::AboveText,
            z: 0,
            col,
            row,
            offset: [3, 1],
            size: [15, 10],
            source: [0, 0, 1, 1],
        }
    }

    #[test]
    fn preceding_image_uses_same_pixel_phase_as_scrolled_cells() {
        let body = GridPlacement {
            viewport: (100, 48),
            origin: (0, 8),
        };
        let pane = PanePlacement {
            id: 1,
            rect: PaneRect {
                x: 3,
                y: 1,
                w: 4,
                h: 3,
            },
        };
        let cell = (10, 12);
        let pixels = PanePixels::for_placement(body, pane.rect, cell);
        let deadline = Instant::now();
        let mut output = ComposedImages::default();
        output.append_pane(pixels, cell, pane.id, 0, vec![image(1, -1)], Some(deadline));
        assert!(output.placements.is_empty());
        assert_eq!(output.next_frame, None);

        output.append_pane(pixels, cell, pane.id, 5, vec![image(1, -1)], Some(deadline));
        assert_eq!(output.placements.len(), 1);
        let image = &output.placements[0];
        assert_eq!(image.origin, (43, 14));
        assert_eq!(image.clip, [30, 20, 40, 28]);
        assert_eq!(image.placement.source, [0, 0, 1, 1]);
        assert_eq!(output.next_frame, Some(deadline));
    }

    #[test]
    fn animation_wake_comes_from_earliest_visible_pane() {
        let body = GridPlacement {
            viewport: (100, 60),
            origin: (0, 0),
        };
        let left = PanePlacement {
            id: 3,
            rect: PaneRect {
                x: 0,
                y: 0,
                w: 4,
                h: 4,
            },
        };
        let right = PanePlacement {
            id: 4,
            rect: PaneRect { x: 6, ..left.rect },
        };
        let now = Instant::now();
        let earlier = now + Duration::from_millis(30);
        let later = now + Duration::from_millis(80);
        let cell = (10, 10);
        let left_pixels = PanePixels::for_placement(body, left.rect, cell);
        let right_pixels = PanePixels::for_placement(body, right.rect, cell);
        let mut output = ComposedImages::default();
        output.append_pane(
            left_pixels,
            cell,
            left.id,
            0,
            vec![image(0, 0)],
            Some(later),
        );
        output.append_pane(
            right_pixels,
            cell,
            right.id,
            0,
            vec![image(0, 0), image(4, 0)],
            Some(earlier),
        );
        output.append_pane(
            right_pixels,
            cell,
            right.id,
            0,
            vec![image(4, 0)],
            Some(now),
        );
        assert_eq!(output.placements.len(), 2);
        assert_eq!(output.placements[0].pane_id, 3);
        assert_eq!(output.placements[1].pane_id, 4);
        assert_eq!(output.placements[1].origin, (63, 1));
        assert_eq!(output.next_frame, Some(earlier));
    }
}
