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
) -> Result<Vec<Decoded>> {
    let mut ids = HashSet::new();
    let mut budget = MAX_FRAME_IMAGE_BYTES;
    let mut result = Vec::new();
    for wire in surfaces {
        let id = (wire.pane, wire.id);
        ensure!(ids.insert(id), "duplicate document");
        wire.size.validate()?;
        let frame = &wire.frame;
        ensure!(
            (1..=16384).contains(&frame.width) && (1..=16384).contains(&frame.height),
            "invalid viewport dimensions"
        );
        let cached = previous.and_then(|s| {
            s.surfaces
                .iter()
                .find(|doc| doc.id() == id && doc.wire.frame.png == frame.png)
        });
        let image = match cached {
            Some(doc) => doc.image.clone(),
            None => decode_png(&frame.png, budget)?,
        };
        budget = budget
            .checked_sub(image.rgba.len())
            .context("web surfaces exceed frame budget")?;
        result.push(Decoded { wire, image });
    }
    result.sort_by_key(|doc| doc.wire.instance.is_none());
    Ok(result)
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
