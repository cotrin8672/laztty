use super::{BoundedText, BoundedVec, MAX_FRAME_CELLS, MAX_FRAME_TEXT_BYTES};
use anyhow::{Result, ensure};
use laztty_display::{SizedText, SizedTextClip};
use serde::{Deserialize, Serialize};

const MAX_TEXT: usize = 4096;
const MAX_CLIPS: usize = 49 * 7;
pub(super) type SizedTextList = BoundedVec<WireSizedText, MAX_FRAME_CELLS>;

#[derive(Serialize, Deserialize)]
pub(super) struct WireSizedText {
    origin: [i32; 2],
    size: [u8; 2],
    fraction: [u8; 2],
    align: [u8; 2],
    text: BoundedText<MAX_TEXT>,
    clips: BoundedVec<SizedTextClip, MAX_CLIPS>,
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(
    size_of::<WireSizedText>() <= 64,
    "hot-path layout budget exceeded; re-measure on x64 and see docs/quality.md before raising"
);

pub(super) fn encode(
    blocks: &[SizedText],
    cols: u16,
    rows: u16,
    preceding: bool,
) -> Result<Option<SizedTextList>> {
    if blocks.is_empty() {
        return Ok(None);
    }
    ensure!(
        blocks.len() <= MAX_FRAME_CELLS,
        "too many sized text blocks"
    );
    let blocks = BoundedVec(
        blocks
            .iter()
            .map(|block| WireSizedText {
                origin: block.origin,
                size: block.size,
                fraction: block.fraction,
                align: block.align,
                text: BoundedText(block.text.clone()),
                clips: BoundedVec(block.clips.clone()),
            })
            .collect(),
    );
    validate(Some(&blocks), cols, rows, preceding)?;
    Ok(Some(blocks))
}

pub(super) fn text_byte_count(blocks: Option<&SizedTextList>) -> usize {
    blocks.map_or(0, |blocks| {
        blocks.0.iter().map(|block| block.text.0.len()).sum()
    })
}

pub(super) fn validate(
    blocks: Option<&SizedTextList>,
    cols: u16,
    rows: u16,
    preceding: bool,
) -> Result<()> {
    let Some(blocks) = blocks else {
        return Ok(());
    };
    ensure!(
        text_byte_count(Some(blocks)) <= MAX_FRAME_TEXT_BYTES,
        "sized text exceeds frame text limit"
    );
    let top = -i32::from(preceding);
    let mut remaining = usize::from(cols) * (usize::from(rows) + usize::from(preceding));
    for block in &blocks.0 {
        let [width, height] = block.size;
        let [n, d] = block.fraction;
        let [x, y] = block.origin;
        ensure!(
            (1..=49).contains(&width)
                && (1..=7).contains(&height)
                && width.is_multiple_of(height)
                && width / height <= 7
                && ((n == 0 && d == 0) || (n > 0 && n < d && d <= 15))
                && block.align.iter().all(|&value| value <= 2)
                && !block.text.0.is_empty()
                && block.text.0.len() <= MAX_TEXT
                && !block.clips.0.is_empty()
                && block.clips.0.len() <= MAX_CLIPS
                && (-48..i32::from(cols)).contains(&x)
                && ((top - 6)..i32::from(rows)).contains(&y),
            "invalid sized text block"
        );
        for clip in &block.clips.0 {
            let [dx, dy] = clip.offset.map(i32::from);
            let [w, h] = clip.size.map(i32::from);
            ensure!(
                w != 0
                    && h != 0
                    && dx + w <= i32::from(width)
                    && dy + h <= i32::from(height)
                    && x + dx >= 0
                    && y + dy >= top
                    && x + dx + w <= i32::from(cols)
                    && y + dy + h <= i32::from(rows),
                "sized text clip outside frame"
            );
            let cells = usize::try_from(w)
                .ok()
                .and_then(|w| usize::try_from(h).ok().and_then(|h| w.checked_mul(h)))
                .ok_or_else(|| anyhow::anyhow!("sized text exceeds frame cell count"))?;
            remaining = remaining
                .checked_sub(cells)
                .ok_or_else(|| anyhow::anyhow!("sized text exceeds frame cell count"))?;
        }
    }
    Ok(())
}

pub(super) fn decode(blocks: Option<SizedTextList>) -> Vec<SizedText> {
    blocks
        .into_iter()
        .flat_map(|blocks| blocks.0)
        .map(|block| SizedText {
            origin: block.origin,
            size: block.size,
            fraction: block.fraction,
            align: block.align,
            text: block.text.0,
            clips: block.clips.0,
        })
        .collect()
}
