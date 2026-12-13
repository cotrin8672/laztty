use super::{Decoded, Scene, Surface};
use anyhow::{Context, Result, ensure};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use laztty_core::{Image, MAX_FRAME_IMAGE_BYTES};
use std::{
    collections::HashSet,
    io::Cursor,
    sync::atomic::{AtomicU64, Ordering},
};

pub(in crate::session_window) fn decode(
    surfaces: Vec<Surface>,
    previous: Option<&Scene>,
) -> Vec<Decoded> {
    decode_with_budget(surfaces, previous, MAX_FRAME_IMAGE_BYTES)
}

fn decode_with_budget(
    surfaces: Vec<Surface>,
    previous: Option<&Scene>,
    mut budget: usize,
) -> Vec<Decoded> {
    let mut ids = HashSet::new();
    let mut result = Vec::new();
    for wire in surfaces {
        let id = (wire.pane, wire.id);
        let frame = &wire.frame;
        // Web content is optional. A malformed or over-budget document must
        // not prevent this window from rendering the terminal or other pages.
        if !ids.insert(id)
            || wire.size.validate().is_err()
            || !(1..=16384).contains(&frame.width)
            || !(1..=16384).contains(&frame.height)
        {
            continue;
        }
        let cached = previous.and_then(|s| {
            s.surfaces
                .iter()
                .find(|doc| doc.id() == id && doc.wire.frame.png == frame.png)
        });
        let image = match cached {
            Some(doc) => doc.image.clone(),
            None => match decode_png(&frame.png, budget) {
                Ok(image) => image,
                Err(_) => continue,
            },
        };
        let Some(next) = budget.checked_sub(image.rgba.len()) else {
            continue;
        };
        budget = next;
        result.push(Decoded { wire, image });
    }
    result.sort_by_key(|doc| doc.wire.instance.is_none());
    result
}

fn decode_png(encoded: &str, budget: usize) -> Result<Image> {
    // Keep WebView and terminal image generations in separate halves of the
    // texture cache's sequence space.
    static GENERATION: AtomicU64 = AtomicU64::new(1 << 63);
    let bytes = STANDARD.decode(encoded)?;
    let mut decoder = png::Decoder::new(Cursor::new(bytes));
    decoder.set_transformations(png::Transformations::normalize_to_color8());
    let mut reader = decoder.read_info()?;
    let (width, height) = reader.info().size();
    let pixels = (width as usize).saturating_mul(height as usize);
    ensure!(
        pixels <= budget / 4 && pixels <= 16_777_216,
        "surface PNG exceeds pixel budget"
    );
    let mut buf = vec![
        0;
        reader
            .output_buffer_size()
            .context("invalid screenshot size")?
    ];
    let info = reader.next_frame(&mut buf)?;
    ensure!(
        (info.width, info.height) == (width, height),
        "unexpected animated screenshot"
    );
    let rgba = match info.color_type {
        png::ColorType::Rgba => buf,
        png::ColorType::Rgb => buf
            .as_chunks::<3>()
            .0
            .iter()
            .flat_map(|rgb| [rgb[0], rgb[1], rgb[2], 255])
            .collect(),
        _ => anyhow::bail!("unsupported screenshot color"),
    };
    ensure!(rgba.len() == pixels * 4, "invalid WebView2 screenshot");
    Ok(Image {
        id: 0,
        generation: GENERATION.fetch_add(1, Ordering::Relaxed),
        width,
        height,
        rgba: rgba.into(),
    })
}

#[test]
fn a_page_over_budget_cannot_discard_another_pages_pixels() {
    use crate::surface_host::Frame;
    let mut bytes = Vec::new();
    let mut encoder = png::Encoder::new(&mut bytes, 1, 1);
    encoder.set_color(png::ColorType::Rgba);
    encoder
        .write_header()
        .unwrap()
        .write_image_data(&[0, 1, 2, 3])
        .unwrap();
    let pages = (1..=2)
        .map(|id| Surface {
            reuse_png: false,
            pane: id,
            id,
            interactive: true,
            instance: None,
            focused: false,
            size: laztty_surface::CellSize { rows: 1, cols: 1 },
            frame: Frame {
                width: 1,
                height: 1,
                png: STANDARD.encode(&bytes),
                caret: None,
            },
        })
        .collect();
    let decoded = decode_with_budget(pages, None, 4);
    assert_eq!(decoded.len(), 1);
    assert_eq!(decoded[0].pane(), 1);
}
