use super::*;

pub(crate) fn fixture_frame(cols: u16, rows: u16) -> Frame {
    crate::host::compose::tests::frame(cols, rows, "old")
}

fn pane(id: PaneId, x: u16, y: u16, w: u16, h: u16) -> PanePlacement {
    PanePlacement {
        id,
        rect: PaneRect { x, y, w, h },
    }
}

const BODY: GridPlacement = GridPlacement {
    origin: (7, 3),
    viewport: (200, 150),
};
const CELL: (u32, u32) = (9, 16);

fn clip(xywh: [u32; 4]) -> Option<ExtentRect> {
    Some(ExtentRect::from_xywh(xywh))
}

fn horizontal() -> SplitAnimation {
    let before = [pane(1, 2, 1, 10, 6)];
    let after = [pane(1, 2, 1, 4, 6), pane(2, 7, 1, 5, 6)];
    SplitAnimation::new(&before, &after, BODY, CELL, None, |id| {
        assert_eq!(id, 1);
        Some(fixture_frame(10, 6))
    })
    .unwrap()
}

#[test]
fn one_subpixel_divider_partitions_the_parent() {
    let animation = horizontal();
    let start = animation.sample(0.);
    assert_eq!(start.pane(1).unwrap().clip, clip([25, 19, 90, 96]));
    assert_eq!(start.pane(2).unwrap().clip, None);
    assert_eq!(start.dividers().count(), 0);
    assert_eq!(start.source_frame(1).unwrap().cols, 10);

    let halfway = animation.sample(0.5);
    assert_eq!(
        halfway.pane(1).unwrap(),
        PanePixels {
            origin: (25, 19),
            clip: clip([25, 19, 63, 96])
        }
    );
    assert_eq!(
        halfway.pane(2).unwrap(),
        PanePixels {
            origin: (92, 19),
            clip: clip([92, 19, 23, 96])
        }
    );
    let divider = halfway.dividers().next().unwrap();
    assert_eq!(divider.pixels.clip, clip([88, 19, 4, 96]));
    assert!(!halfway.pane(1).unwrap().contains((88, 30)));
    assert!(!halfway.pane(2).unwrap().contains((91, 30)));
    assert!(halfway.contains((91, 30)));
    assert!(!halfway.contains((115, 30)));

    let end = animation.sample(1.);
    assert_eq!(end.pane(1).unwrap().clip, clip([25, 19, 36, 96]));
    assert_eq!(end.pane(2).unwrap().clip, clip([70, 19, 45, 96]));
}

#[test]
fn nested_split_retargets_from_last_presented_rectangles() {
    let prior = horizontal().sample(0.5);
    let before = [pane(1, 2, 1, 4, 6), pane(2, 7, 1, 5, 6)];
    let after = [
        pane(1, 2, 1, 4, 6),
        pane(2, 7, 4, 5, 3),
        pane(3, 7, 1, 5, 2),
    ];
    let nested = SplitAnimation::new(&before, &after, BODY, CELL, Some(&prior), |id| {
        assert_eq!(id, 2);
        Some(fixture_frame(5, 6))
    })
    .unwrap();
    let start = nested.sample(0.);
    assert_eq!(start.pane(1), prior.pane(1));
    assert_eq!(start.pane(2), prior.pane(2));
    assert_eq!(start.pane(3).unwrap().clip, None);
    assert_eq!(
        start.dividers().next().unwrap().pixels,
        prior.dividers().next().unwrap().pixels
    );
    assert_eq!(start.source_frame(1).unwrap().cols, 10);
    assert_eq!(start.source_frame(2).unwrap().rows, 6);

    let halfway = nested.sample(0.5);
    assert_eq!(halfway.pane(2).unwrap().origin, (81, 43));
    assert_eq!(halfway.pane(3).unwrap().clip, clip([81, 19, 34, 16]));
    let joined = halfway
        .dividers()
        .find(|divider| !divider.vertical)
        .unwrap();
    assert_eq!(joined.pixels.clip.unwrap().x, 81);
    assert_eq!(joined.stroke_clip[0], 77);
    let end = nested.sample(1.);
    for pane in after {
        assert_eq!(
            end.pane(pane.id),
            Some(PanePixels::for_placement(BODY, pane.rect, CELL))
        );
    }
}

#[test]
fn moving_border_meets_the_static_divider_on_each_side() {
    let cases = [
        // A horizontal border meeting the right or left edge of its parent pane.
        (
            [pane(1, 0, 0, 5, 7), pane(2, 6, 0, 5, 7)],
            [
                pane(1, 0, 0, 5, 3),
                pane(2, 6, 0, 5, 7),
                pane(3, 0, 4, 5, 3),
            ],
            false,
            (7, 57),
        ),
        (
            [pane(1, 6, 0, 5, 7), pane(2, 0, 0, 5, 7)],
            [
                pane(1, 6, 0, 5, 3),
                pane(2, 0, 0, 5, 7),
                pane(3, 6, 4, 5, 3),
            ],
            false,
            (56, 106),
        ),
        // A vertical border meeting the bottom or top edge of its parent pane.
        (
            [pane(1, 0, 0, 9, 4), pane(2, 0, 5, 9, 4)],
            [
                pane(1, 0, 0, 4, 4),
                pane(2, 0, 5, 9, 4),
                pane(3, 5, 0, 4, 4),
            ],
            true,
            (3, 75),
        ),
        (
            [pane(1, 0, 5, 9, 4), pane(2, 0, 0, 9, 4)],
            [
                pane(1, 0, 5, 4, 4),
                pane(2, 0, 0, 9, 4),
                pane(3, 5, 5, 4, 4),
            ],
            true,
            (75, 147),
        ),
    ];
    for (before, after, vertical, expected_extent) in cases {
        let old = before[0].rect;
        let animation = SplitAnimation::new(&before, &after, BODY, CELL, None, |_| {
            Some(fixture_frame(old.w, old.h))
        })
        .unwrap();
        let frame = animation.sample(0.5);
        let divider = frame.dividers().next().unwrap();
        assert_eq!(divider.vertical, vertical);
        let along = usize::from(vertical);
        let start = divider.stroke_clip[along];
        assert_eq!(
            (start, start + divider.stroke_clip[along + 2]),
            expected_extent
        );
    }
}

#[test]
fn opening_card_grows_perpendicularly_from_its_split_edge() {
    let before = [pane(1, 2, 1, 10, 6)];
    let cases = [
        // Left, right, above and below. The opening card expands around its
        // perpendicular center while the retained pane yields along the split axis.
        (
            [pane(2, 2, 1, 4, 6), pane(1, 7, 1, 5, 6)],
            [48, 19, 67, 96],
            [25, 43, 18, 48],
            [43, 19, 5, 96],
        ),
        (
            [pane(1, 2, 1, 4, 6), pane(2, 7, 1, 5, 6)],
            [25, 19, 63, 96],
            [92, 43, 23, 48],
            [88, 19, 4, 96],
        ),
        (
            [pane(2, 2, 1, 10, 2), pane(1, 2, 4, 10, 3)],
            [25, 43, 90, 72],
            [47, 19, 46, 16],
            [25, 35, 90, 8],
        ),
        (
            [pane(1, 2, 1, 10, 2), pane(2, 2, 4, 10, 3)],
            [25, 19, 90, 64],
            [47, 91, 46, 24],
            [25, 83, 90, 8],
        ),
    ];
    for (after, retained, opening, gutter) in cases {
        let animation =
            SplitAnimation::new_with_cards(&before, &after, BODY, CELL, None, true, |id| {
                assert_eq!(id, 1);
                Some(fixture_frame(10, 6))
            })
            .unwrap();
        let start = animation.sample(0.);
        assert_eq!(start.pane(1).unwrap().clip, clip([25, 19, 90, 96]));
        assert_eq!(start.pane(2).unwrap().clip, None);

        let middle = animation.sample(0.5);
        assert_eq!(middle.pane(1).unwrap().clip, clip(retained));
        assert_eq!(middle.pane(2).unwrap().clip, clip(opening));
        assert_eq!(middle.dividers().next().unwrap().pixels.clip, clip(gutter));

        let end = animation.sample(1.);
        for pane in after {
            assert_eq!(
                end.pane(pane.id),
                Some(PanePixels::for_placement(BODY, pane.rect, CELL))
            );
        }
    }
}

#[test]
fn nesting_an_opening_card_preserves_the_displayed_growth() {
    let before = [pane(1, 2, 1, 10, 6)];
    let after = [pane(2, 2, 1, 4, 6), pane(1, 7, 1, 5, 6)];
    let prior = SplitAnimation::new_with_cards(&before, &after, BODY, CELL, None, true, |_| {
        Some(fixture_frame(10, 6))
    })
    .unwrap()
    .sample(0.5);
    let nested = [pane(3, 2, 1, 4, 2), pane(2, 2, 4, 4, 3), after[1]];
    let animation =
        SplitAnimation::new_with_cards(&after, &nested, BODY, CELL, Some(&prior), true, |id| {
            assert_eq!(id, 2);
            Some(fixture_frame(4, 6))
        })
        .unwrap();

    let start = animation.sample(0.);
    assert_eq!(start.pane(1), prior.pane(1));
    assert_eq!(start.pane(2), prior.pane(2));
    assert_eq!(start.pane(3).unwrap().clip, None);

    let middle = animation.sample(0.5);
    assert_eq!(middle.pane(3).unwrap().clip, clip([29, 31, 19, 16]));
    assert_eq!(middle.pane(2).unwrap().clip, clip([25, 55, 27, 48]));
}

#[test]
fn opening_card_does_not_expose_the_next_divider_as_a_resize_target() {
    let before = [pane(1, 2, 1, 13, 6)];
    let after = [pane(2, 2, 1, 6, 6), pane(1, 9, 1, 6, 6)];
    let prior = SplitAnimation::new_with_cards(&before, &after, BODY, CELL, None, true, |_| {
        Some(fixture_frame(13, 6))
    })
    .unwrap()
    .sample(0.5);
    let nested = [pane(3, 2, 1, 2, 6), pane(2, 5, 1, 3, 6), after[1]];
    let start =
        SplitAnimation::new_with_cards(&after, &nested, BODY, CELL, Some(&prior), true, |_| {
            Some(fixture_frame(6, 6))
        })
        .unwrap()
        .sample(0.);

    let point = (45, 50);
    assert!(prior.contains(point));
    assert!(start.pane(2).unwrap().contains(point));
    assert!(!start.pane(3).unwrap().contains(point));
    assert!(start.contains(point));
    assert!(!start.contains((44, 10)));
}

#[test]
fn closing_recently_opened_card_retargets_the_presented_ink() {
    let settled = [pane(1, 2, 1, 10, 6)];
    let divided = [pane(2, 2, 1, 4, 6), pane(1, 7, 1, 5, 6)];
    let opening =
        SplitAnimation::new_with_cards(&settled, &divided, BODY, CELL, None, true, |_| {
            Some(fixture_frame(10, 6))
        })
        .unwrap()
        .sample(0.5);
    let closing =
        SplitAnimation::close(&divided, &settled, BODY, CELL, Some(&opening), true, |id| {
            assert_eq!(id, 2);
            Some(fixture_frame(4, 6))
        })
        .unwrap();
    let start = closing.sample(0.);
    assert_eq!(start.pane(1), opening.pane(1));
    assert_eq!(start.pane(2), opening.pane(2));
    assert!(std::ptr::eq(
        start.source_frame(1).unwrap(),
        opening.source_frame(1).unwrap()
    ));
    assert_eq!(start.retained_source_at((30, 50)), None);
    assert!(start.contains((30, 50)));
    let midway = closing.sample(0.5);
    let ExtentRect { width, height, .. } = midway.pane(2).unwrap().clip.unwrap();
    assert!(width < 18 && height < 48);
    assert_eq!(midway.retiring_pane().unwrap().2, 0.5);
    let end = closing.sample(1.);
    assert_eq!(end.pane(1).unwrap().clip, clip([25, 19, 90, 96]));
    assert_eq!(end.pane(2).unwrap().clip, None);
}

#[test]
fn closing_a_leaf_gives_its_space_to_a_whole_sibling_subtree() {
    let before = [
        pane(1, 0, 0, 4, 5),
        pane(2, 5, 0, 4, 2),
        pane(3, 5, 3, 4, 2),
        pane(4, 10, 0, 4, 5),
    ];
    let after = [pane(2, 0, 0, 9, 2), pane(3, 0, 3, 9, 2), before[3]];
    let closing = SplitAnimation::close(&before, &after, BODY, CELL, None, true, |id| {
        let old = before.iter().find(|pane| pane.id == id).unwrap();
        assert_ne!(id, 4);
        Some(fixture_frame(old.rect.w, old.rect.h))
    })
    .unwrap();
    let midway = closing.sample(0.5);
    assert!(midway.pane(2).unwrap().clip.unwrap().width > 4 * CELL.0);
    assert_eq!(
        midway.pane(2).unwrap().origin.0,
        midway.pane(3).unwrap().origin.0
    );
    assert!(midway.pane(4).is_none());
    assert_eq!(midway.source_frame(2).unwrap().cols, 4);
    assert_eq!(closing.sample(1.).pane(3).unwrap().origin.0, BODY.origin.0);
    assert!(
        SplitAnimation::close(&before, &after[..1], BODY, CELL, None, true, |_| {
            panic!("multiple exits should settle without capture")
        })
        .is_none()
    );
}

#[test]
fn classic_close_moves_then_erases_the_divider() {
    let before = [pane(1, 2, 1, 4, 6), pane(2, 7, 1, 5, 6)];
    let after = [pane(1, 2, 1, 10, 6)];
    let close = SplitAnimation::close(&before, &after, BODY, CELL, None, false, |_| {
        Some(fixture_frame(4, 6))
    })
    .unwrap();
    let first = close.sample(0.);
    let mid = close.sample(0.5);
    assert_eq!(
        first.dividers().next().unwrap().pixels.clip,
        clip([61, 19, 9, 96])
    );
    let ExtentRect { x, width, .. } = mid.dividers().next().unwrap().pixels.clip.unwrap();
    assert!(x > 61 && width < 9);
    assert!(close.sample(1.).dividers().next().is_none());
}
