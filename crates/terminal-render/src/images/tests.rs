use super::*;
#[cfg(feature = "gpu-audit")]
use crate::{
    FrameOverlays, PaneBackground, PaneFocus, Renderer, ScrolledPane,
    test_support::{HiddenWindow, bgra, blank_frame, pixel},
};
#[cfg(feature = "gpu-audit")]
use laztty_display::{Frame, Rgb};
use std::sync::Arc;
#[cfg(feature = "gpu-audit")]
use windows::core::{Result, w};

fn picture(generation: u64, rgba: [u8; 4]) -> PaneImage {
    PaneImage {
        pane_id: 1,
        placement: ImagePlacement {
            image: Image {
                id: 17,
                generation,
                width: 1,
                height: 1,
                rgba: Arc::from(rgba),
            },
            layer: ImageLayer::AboveText,
            z: 0,
            col: 0,
            row: 0,
            offset: [0, 0],
            size: [1, 1],
            source: [0, 0, 1, 1],
        },
        origin: (0, 0),
        clip: [0, 0, u32::MAX, u32::MAX],
    }
}

#[cfg(feature = "gpu-audit")]
fn with_renderer(test: impl FnOnce(&mut Renderer) -> Result<()>) -> Result<()> {
    let window = HiddenWindow::with_size(w!("Kitty GPU readback"), 256, 128)?;
    // SAFETY: The renderer drops before its window on the same thread.
    let mut renderer = unsafe { Renderer::new(window.0.0 as isize, 96, 0.5, None, 12.)? };
    test(&mut renderer)
}

#[cfg(feature = "gpu-audit")]
fn capture(
    renderer: &mut Renderer,
    frame: &Frame,
    overlays: FrameOverlays<'_>,
    background: Option<&rune_gpu::TextureView>,
) -> Result<Vec<[u8; 4]>> {
    renderer.capture_readback(frame, true, overlays, background)
}

#[test]
fn kitty_rejects_unsupported_texture_dimensions_and_storage() {
    let mut image = picture(1, [17, 29, 197, 255]).placement.image;
    assert_eq!(texture_bytes(&image, 1), Some(4));
    assert_eq!(texture_bytes(&image, 0), None);
    image.width = 2;
    assert_eq!(texture_bytes(&image, 1), None);
    assert_eq!(texture_bytes(&image, 2), None);
    image.width = u32::MAX;
    assert_eq!(texture_bytes(&image, u32::MAX), None);
}

#[test]
fn cropped_image_tiles_share_a_fractional_destination_edge() {
    let mut image = picture(1, [0; 4]);
    let bitmap = &mut image.placement.image;
    bitmap.width = 5;
    bitmap.height = 2;
    bitmap.rgba = (0..10).flat_map(|v| [v, 0, 0, 255]).collect();
    image.placement.source = [1, 0, 4, 2];
    image.placement.size = [7, 3];
    image.origin = (-1, 0);
    image.clip = [1, 0, 4, 4];

    let tiles = Tile::from_image(&image.placement.image, 3);
    assert_eq!(tiles.len(), 2);
    assert_eq!(tiles[0].source, [0, 0, 3, 2]);
    assert_eq!(tiles[1].source, [3, 0, 2, 2]);
    assert_eq!(
        tiles[1].pixels.rgba(),
        [3, 0, 0, 255, 4, 0, 0, 255, 8, 0, 0, 255, 9, 0, 0, 255]
    );
    let projection = Projection::clipped(&image, (8, 4)).unwrap();
    assert_eq!(
        projection.tile(tiles[0].source),
        Some(([1., 0., 1., 3.], [-3.75, 0., 5.25, 3.]))
    );
    assert_eq!(
        projection.tile(tiles[1].source),
        Some(([2., 0., 3., 3.], [0.5, 0., 3.5, 3.]))
    );
}

#[cfg(feature = "gpu-audit")]
#[test]
#[ignore = "requires Windows DirectComposition and DX12 texture readback"]
fn kitty_layers_and_clipped_source_pixels() -> Result<()> {
    with_renderer(|renderer| {
        let (cw, ch) = renderer.cell_size();
        let (width, height) = (6 * cw, 2 * ch);
        renderer.resize(width, height, 96)?;
        let mut frame = blank_frame(6, 2);
        let default = frame.default_bg;
        let cells = frame.cells_mut();
        for cell in &mut cells[1..3] {
            cell.default_background = false;
        }
        cells[2].strikeout = true;
        cells[3].strikeout = true;
        renderer.set_pane_focus(Some(PaneFocus {
            active: [0, 0, 5, 2],
            dividers: Vec::new(),
            backgrounds: vec![
                PaneBackground {
                    rect: [0, 0, 5, 2],
                    color: default,
                },
                PaneBackground {
                    rect: [5, 0, 1, 2],
                    color: Rgb {
                        r: 44,
                        g: 44,
                        b: 44,
                    },
                },
            ],
        }));
        let mut low = picture(1, [255, 0, 0, 255]);
        low.placement.layer = ImageLayer::BelowBackground;
        low.placement.size = [3 * cw, ch];
        let mut middle = picture(2, [0, 255, 0, 255]);
        middle.placement.layer = ImageLayer::BelowText;
        middle.placement.size = [cw, ch];
        middle.origin.0 = i64::from(2 * cw);
        let mut top = picture(3, [0, 0, 255, 255]);
        top.placement.size = [cw, ch];
        top.origin.0 = i64::from(3 * cw);
        let mut above_top = picture(4, [255, 0, 0, 128]);
        above_top.placement.z = 1;
        above_top.placement.size = top.placement.size;
        above_top.origin = top.origin;
        let mut translucent = picture(5, [128, 64, 32, 128]);
        translucent.origin.0 = i64::from(4 * cw);
        let mut scrolled = picture(6, [0; 4]);
        scrolled.placement.layer = ImageLayer::BelowText;
        scrolled.placement.image.width = 2;
        scrolled.placement.image.height = 3;
        scrolled.placement.image.rgba = Arc::from([
            255, 0, 255, 255, 255, 255, 0, 255, 255, 0, 255, 255, 255, 0, 0, 255, 255, 0, 255, 255,
            0, 255, 255, 255,
        ]);
        scrolled.origin = (i64::from(5 * cw - 4), i64::from(ch - 3));
        scrolled.clip = [0, ch, 5 * cw, ch];
        scrolled.placement.size = [8, 6];
        scrolled.placement.source = [1, 0, 1, 3];
        let mut preceding = blank_frame(5, 2);
        preceding.cells_mut()[4].default_background = false;
        let shifted = [ScrolledPane {
            rect: [0, 1, 5, 1],
            offset: 3,
            active: true,
            cursor_position: None,
            frame: preceding,
        }];
        let images = [low, middle, scrolled, top, above_top, translucent];

        let plain = capture(
            renderer,
            &frame,
            FrameOverlays {
                scrolled: &shifted,
                images: &images,
                ..Default::default()
            },
            None,
        )?;
        let overlay = renderer.add_terminal_webview()?;
        let background = renderer.readback_texture();
        let layered = capture(
            renderer,
            &frame,
            FrameOverlays {
                scrolled: &shifted,
                images: &images,
                ..Default::default()
            },
            Some(&background.create_view(&Default::default())),
        )?;
        #[cfg(debug_assertions)]
        assert_eq!(
            renderer.images.as_ref().unwrap().scene.images.copies,
            images.len() as u64
        );
        drop(overlay);

        let bg = bgra(default);
        for pixels in [&plain, &layered] {
            let at = |x, y| pixel(pixels, width, x, y);
            assert_eq!(at(0, 0), [0, 0, 255, 255], "low-z image over pane default");
            assert_eq!(
                at(cw, 0),
                bg,
                "explicit default-colored background over low-z image"
            );
            assert_eq!(
                at(2 * cw, 0),
                [0, 255, 0, 255],
                "middle image over explicit background"
            );
            assert_eq!(
                at(2 * cw + 1, ch / 2),
                [255; 4],
                "terminal foreground over middle image"
            );
            assert_eq!(
                at(3 * cw + 1, ch / 2),
                [127, 0, 128, 255],
                "stacked above-text images over the foreground"
            );
            // Magnifying this KGP crop must never mix in the magenta column outside it.
            assert_eq!(
                at(5 * cw - 1, ch),
                [0, 0, 255, 255],
                "partly visible source row"
            );
            assert_eq!(
                at(5 * cw - 1, ch + 1),
                [255, 255, 0, 255],
                "remaining source rows"
            );
            assert_eq!(
                at(5 * cw - 5, ch),
                bg,
                "shifted cell background outside image"
            );
        }
        let layered_at = |x, y| layered[(y * width + x) as usize];
        assert_eq!(
            layered_at(4 * cw, 0),
            [16, 32, 64, 128],
            "premultiplied image over the WebView plane"
        );
        assert_eq!(
            layered_at(5 * cw - 1, ch - 1),
            [0; 4],
            "pane top clips the preceding image"
        );
        assert_eq!(
            layered_at(5 * cw, ch),
            [0; 4],
            "image cannot bleed into the sibling pane"
        );
        assert_eq!(
            layered_at(5 * cw - 1, ch + 3),
            [0; 4],
            "no image pixels below the destination"
        );
        Ok(())
    })
}

#[cfg(feature = "gpu-audit")]
#[test]
#[ignore = "requires Windows DirectComposition and DX12 texture readback"]
fn kitty_texture_cache_reuses_generations_within_limits() -> Result<()> {
    with_renderer(|renderer| {
        let (cw, ch) = renderer.cell_size();
        renderer.resize(cw, ch, 96)?;
        let frame = blank_frame(1, 1);
        let red = [255, 0, 0, 255];
        let large_picture = || {
            let mut image = picture(1, red);
            // A standalone Rune atlas page would normally be retired while hidden.
            image.placement.image.width = 1025;
            image.placement.image.rgba = red.repeat(1025).into();
            image
        };
        let first = [large_picture()];
        let initial = capture(
            renderer,
            &frame,
            FrameOverlays {
                images: &first,
                ..Default::default()
            },
            None,
        )?;
        assert_eq!(initial[0], [0, 0, 255, 255]);
        let key = TextureKey {
            pane: 1,
            generation: 1,
        };
        let original = renderer
            .images
            .as_ref()
            .unwrap()
            .textures
            .peek(&key)
            .unwrap()
            .tiles[0]
            .pixels
            .signature();
        drop(first);
        let hidden = capture(renderer, &frame, FrameOverlays::default(), None)?;
        assert_eq!(hidden[0][..3], [12; 3]);
        assert!((127..=128).contains(&hidden[0][3]));
        for (width, height, dpi) in [(cw + 1, ch, 96), (cw + 3, ch + 2, 120)] {
            renderer.resize(width, height, dpi)?;
            let resized = capture(renderer, &frame, FrameOverlays::default(), None)?;
            assert_eq!(resized[0], hidden[0]);
            let cache = renderer.images.as_ref().unwrap();
            assert_eq!(cache.viewport, (width, height));
            assert!(!cache.has_draws());
            let pixels = &cache.textures.peek(&key).unwrap().tiles[0].pixels;
            assert!(cache.scene.images.has_slot(pixels, 0));
        }
        renderer.resize(cw, ch, 96)?;
        let mut moved = large_picture();
        moved.origin = (1, 1);
        moved.clip = [1, 1, cw - 1, ch - 1];
        let second = [moved];
        let repositioned = capture(
            renderer,
            &frame,
            FrameOverlays {
                images: &second,
                ..Default::default()
            },
            None,
        )?;
        assert_eq!(repositioned[0], hidden[0]);
        assert_eq!(repositioned[(cw + 1) as usize], [0, 0, 255, 255]);
        let cache = renderer.images.as_ref().unwrap();
        assert_eq!(
            cache.textures.peek(&key).unwrap().tiles[0]
                .pixels
                .signature(),
            original
        );
        #[cfg(debug_assertions)]
        assert_eq!(cache.scene.images.copies, 1);

        let update = [picture(2, [0, 255, 0, 255])];
        assert_eq!(update[0].placement.image.id, second[0].placement.image.id);
        let updated = capture(
            renderer,
            &frame,
            FrameOverlays {
                images: &update,
                ..Default::default()
            },
            None,
        )?;
        assert_eq!(updated[0], [0, 255, 0, 255]);
        #[cfg(debug_assertions)]
        assert_eq!(renderer.images.as_ref().unwrap().scene.images.copies, 2);
        assert_eq!(
            capture(renderer, &frame, FrameOverlays::default(), None)?[0],
            hidden[0]
        );
        renderer.forget_pane_images(1);
        assert!(renderer.images.as_ref().unwrap().textures.is_empty());
        assert_eq!(
            capture(renderer, &frame, FrameOverlays::default(), None)?[0],
            hidden[0]
        );
        assert!(
            renderer
                .images
                .as_ref()
                .unwrap()
                .scene
                .images
                .pages
                .is_empty()
        );

        let mut images: Vec<_> = (0..=TEXTURE_COUNT as u64)
            .map(|generation| picture(10 + generation, red))
            .collect();
        let mut oversize = picture(9, red);
        oversize.placement.image.width =
            renderer.surface.device.limits().max_texture_dimension_2d + 1;
        images.push(oversize);
        capture(
            renderer,
            &frame,
            FrameOverlays {
                images: &images,
                ..Default::default()
            },
            None,
        )?;
        let cache = renderer.images.as_ref().unwrap();
        #[cfg(debug_assertions)]
        assert_eq!(cache.scene.images.copies, (2 + TEXTURE_COUNT) as u64);
        assert_eq!(cache.textures.len(), TEXTURE_COUNT);
        assert_eq!(cache.bytes, TEXTURE_COUNT * red.len());
        assert_eq!(cache.draws.len(), TEXTURE_COUNT);
        assert!(!cache.textures.contains(&TextureKey {
            pane: 1,
            generation: 10
        }));
        assert!(cache.textures.contains(&TextureKey {
            pane: 1,
            generation: 10 + TEXTURE_COUNT as u64
        }));
        Ok(())
    })
}

#[cfg(feature = "gpu-audit")]
#[test]
#[ignore = "requires Windows DirectComposition and DX12 texture readback"]
fn kitty_filter_preserves_native_pixels_and_tile_edges() -> Result<()> {
    with_renderer(|renderer| {
        let (cw, ch) = renderer.cell_size();
        let width = 4 * cw;
        renderer.resize(width, 2 * ch, 96)?;
        let frame = blank_frame(4, 2);
        let mut image = picture(10, [0; 4]);
        image.placement.image.width = 5;
        image.placement.image.height = 5;
        image.placement.image.rgba = (0..25)
            .flat_map(|i| if i % 2 == 0 { [0, 0, 0, 255] } else { [255; 4] })
            .collect();
        image.placement.source = [0, 0, 5, 5];
        image.placement.size = [5, 5];
        let read = |r: &mut Renderer, img: &PaneImage| {
            capture(
                r,
                &frame,
                FrameOverlays {
                    images: std::slice::from_ref(img),
                    ..Default::default()
                },
                None,
            )
        };
        let native = read(renderer, &image)?;
        for y in 0..5 {
            for x in 0..5 {
                let gray = if (x + y) % 2 == 0 { 0 } else { 255 };
                assert_eq!(pixel(&native, width, x, y), [gray, gray, gray, 255]);
            }
        }
        image.placement.size = [20, 20];
        let single = read(renderer, &image)?;
        assert!(matches!(
            pixel(&single, width, 2, 0),
            [31, 31, 31, 255] | [32, 32, 32, 255]
        ));
        // Shrink the cropped axis but magnify the uncropped axis. The two
        // horizontal texels must still blend instead of rejecting all crops.
        image.placement.source = [1, 0, 2, 5];
        image.placement.size = [1, 10];
        assert!(matches!(
            pixel(&read(renderer, &image)?, width, 0, 0),
            [127, 127, 127, 255] | [128, 128, 128, 255]
        ));
        image.placement.source = [0, 0, 5, 5];
        image.placement.size = [20, 20];
        // Force the production tile builder to use a smaller atlas, without
        // changing Rune's process-wide GPU limit or requiring a 16K adapter.
        let cache = renderer.images.as_mut().unwrap();
        cache.textures.iter_mut().next().unwrap().1.tiles =
            Tile::from_image(&image.placement.image, 3);
        cache.cache_changed = true;
        let tiled = read(renderer, &image)?;
        for y in 0..20 {
            for x in 0..20 {
                let gray = if (x / 4 + y / 4) % 2 == 0 { 0 } else { 255 };
                assert_eq!(
                    pixel(&tiled, width, x, y),
                    [gray, gray, gray, 255],
                    "tile seam at ({x}, {y})"
                );
            }
        }
        Ok(())
    })
}

#[test]
fn kitty_forwards_the_selected_filter_to_rune() {
    let (device, queue) = crate::test_support::warp_device();
    let mut renderer = ImageRenderer::new(&device, rune_gpu::TextureFormat::Bgra8Unorm);
    let mut img = picture(1, [0; 4]);
    img.placement.image.width = 4;
    img.placement.image.height = 4;
    img.placement.image.rgba = [255; 64].into();

    let mut linear_flags = None;
    let mut check = |r: &mut ImageRenderer, im: &PaneImage, expected_nearest: bool| {
        r.prepare(&device, &queue, (16, 16), std::slice::from_ref(im));
        assert!(
            !r.scene.instances.is_empty(),
            "must actually submit an image"
        );
        for tile in &r.scene.state.tiles {
            assert_eq!(
                matches!(tile.filter, ImageFilter::Nearest),
                expected_nearest
            );
        }
        // Compare Rune's actual encoded draw flag to the first, 1:1 Linear case.
        for instance in &r.scene.instances {
            let flags = instance.params[2];
            let linear = *linear_flags.get_or_insert(flags);
            assert_eq!(
                flags != linear,
                expected_nearest,
                "source {:?}, destination {:?}",
                im.placement.source,
                im.placement.size
            );
        }
    };
    for (crop, size, nearest) in [
        ([0, 0, 4, 4], [4, 4], false),
        ([0, 0, 4, 4], [8, 8], false),
        ([1, 0, 2, 4], [1, 8], false),
        ([1, 0, 2, 4], [8, 4], true),
        ([0, 1, 4, 2], [4, 8], true),
    ] {
        img.placement.source = crop;
        img.placement.size = size;
        check(&mut renderer, &img, nearest);
    }
    img.placement.source = [0, 0, 4, 4];
    img.placement.size = [8, 8];
    renderer.textures.iter_mut().next().unwrap().1.tiles =
        Tile::from_image(&img.placement.image, 3);
    renderer.cache_changed = true;
    check(&mut renderer, &img, true);
    assert_eq!(renderer.scene.instances.len(), 4);
}
