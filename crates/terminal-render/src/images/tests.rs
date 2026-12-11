use super::*;
use crate::{FrameOverlays, PaneBackground, PaneFocus, Renderer, ScrolledPane, audit::read_pixels};
use laztty_core::{Frame, Rgb};
use std::sync::Arc;
use windows::{
    Win32::Foundation::HWND,
    Win32::UI::WindowsAndMessaging::*,
    core::{Result, w},
};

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

fn blank_frame(cols: u16, rows: u16) -> Frame {
    let mut frame = crate::trial::fixture();
    frame.cols = cols;
    frame.rows = rows;
    frame
        .cells_mut()
        .truncate(usize::from(cols) * usize::from(rows));
    for cell in frame.cells_mut() {
        cell.text.clear();
        cell.wide = false;
        cell.wide_spacer = false;
    }
    frame
}

fn with_renderer(test: impl FnOnce(&mut Renderer) -> Result<()>) -> Result<()> {
    struct Window(HWND);
    impl Drop for Window {
        fn drop(&mut self) {
            // SAFETY: The owning test creates and drops this HWND on one thread.
            let _ = unsafe { DestroyWindow(self.0) };
        }
    }
    // SAFETY: Valid UTF-16 literals create a hidden test window owned by `Window`.
    let window = Window(unsafe {
        CreateWindowExW(
            WS_EX_NOREDIRECTIONBITMAP,
            w!("STATIC"),
            w!("Kitty GPU readback"),
            WS_POPUP,
            0,
            0,
            256,
            128,
            None,
            None,
            None,
            None,
        )?
    });
    // SAFETY: The renderer drops before its window on the same thread.
    let mut renderer = unsafe { Renderer::new(window.0.0 as isize, 96, 0.5, None, 12.)? };
    test(&mut renderer)
}

fn capture(
    renderer: &mut Renderer,
    frame: &Frame,
    overlays: FrameOverlays<'_>,
    background: Option<&wgpu::TextureView>,
) -> Result<Vec<[u8; 4]>> {
    let texture = renderer.readback_texture();
    renderer.render_with_cursors(
        frame,
        true,
        &texture.create_view(&Default::default()),
        background,
        overlays,
    )?;
    renderer.last_texture = Some(texture);
    read_pixels(renderer)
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

        let bg = [default.b, default.g, default.r, 255];
        for pixels in [&plain, &layered] {
            let at = |x, y| pixels[(y * width + x) as usize];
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
        let original = renderer.images.as_ref().unwrap().textures[&key].tiles[0]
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
            let pixels = &cache.textures[&key].tiles[0].pixels;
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
        assert_eq!(cache.textures[&key].tiles[0].pixels.signature(), original);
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
        assert!(!cache.textures.contains_key(&TextureKey {
            pane: 1,
            generation: 10
        }));
        assert!(cache.textures.contains_key(&TextureKey {
            pane: 1,
            generation: 10 + TEXTURE_COUNT as u64
        }));
        Ok(())
    })
}
