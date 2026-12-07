use crate::ghostty::check;
use anyhow::Result;
use ghostty_vt_rs_sys as vt;
use png::{BitDepth, ColorType, Decoder, Transformations};
use std::{ffi::c_void, io::Cursor, ptr::NonNull, slice, sync::OnceLock};

// Check Ghostty's dimension and terminal storage limits before decoding.
const MAX_DIMENSION: u32 = 10_000;
const _: vt::SysDecodePngFn = Some(decode_png);

pub(super) fn install() -> Result<()> {
    static STATUS: OnceLock<vt::Result::Type> = OnceLock::new();
    let status = STATUS.get_or_init(|| {
        // SAFETY: The callback has static lifetime. Initialization is serialized
        // here and runs before laztty constructs any terminal.
        unsafe {
            vt::ghostty_sys_set(
                vt::SysOption::GHOSTTY_SYS_OPT_DECODE_PNG,
                decode_png as *const c_void,
            )
        }
    });
    check(*status, "install PNG decoder")
}

unsafe extern "C" fn decode_png(
    _: *mut c_void,
    allocator: *const vt::Allocator,
    data: *const u8,
    len: usize,
    out: *mut vt::SysImage,
) -> bool {
    if out.is_null() || data.is_null() || len == 0 || len > isize::MAX as usize {
        return false;
    }
    // SAFETY: Ghostty lends the PNG bytes, allocator, and writable output for
    // the duration of this callback.
    let image = unsafe { decode(slice::from_raw_parts(data, len), allocator) };
    let Some(image) = image else {
        return false;
    };
    // SAFETY: On success Ghostty owns the allocation described by the output.
    unsafe { out.write(image) };
    true
}

// SAFETY: allocator must be valid for the call to decode and for freeing the
// resulting allocation with ghostty_free, or null for the default allocator.
unsafe fn decode(data: &[u8], allocator: *const vt::Allocator) -> Option<vt::SysImage> {
    let mut decoder = Decoder::new(Cursor::new(data));
    decoder.set_transformations(Transformations::normalize_to_color8());
    decoder.set_ignore_text_chunk(true);
    decoder.set_ignore_iccp_chunk(true);
    let (width, height) = decoder.read_header_info().ok()?.size();
    if width == 0 || height == 0 || width > MAX_DIMENSION || height > MAX_DIMENSION {
        return None;
    }
    let pixel_count = (width as usize).checked_mul(height as usize)?;
    let length = pixel_count.checked_mul(4)?;
    if length > super::KITTY_IMAGE_LIMIT_BYTES as usize {
        return None;
    }

    let mut reader = decoder.read_info().ok()?;
    // SAFETY: The allocator is borrowed from the callback. Buffer frees it if
    // decoding fails, otherwise transfers it back to the same allocator's owner.
    let mut buffer = unsafe { Buffer::new(allocator, length) }?;
    let pixels = buffer.bytes();
    let frame = reader.next_frame(pixels).ok()?;
    if frame.width != width || frame.height != height || frame.bit_depth != BitDepth::Eight {
        return None;
    }
    reader.finish().ok()?;
    if frame.color_type != ColorType::Rgba {
        let samples = frame.color_type.samples();
        // Expand packed samples in reverse so writes cannot overtake the input.
        for index in (0..pixel_count).rev() {
            let start = index * samples;
            let red = pixels[start];
            let rgba = match frame.color_type {
                ColorType::Grayscale => [red, red, red, 255],
                ColorType::GrayscaleAlpha => [red, red, red, pixels[start + 1]],
                ColorType::Rgb => [red, pixels[start + 1], pixels[start + 2], 255],
                ColorType::Indexed | ColorType::Rgba => return None,
            };
            pixels[index * 4..index * 4 + 4].copy_from_slice(&rgba);
        }
    }
    let data = buffer.data.as_ptr();
    std::mem::forget(buffer);
    Some(vt::SysImage {
        width,
        height,
        data,
        data_len: length,
    })
}

struct Buffer {
    allocator: *const vt::Allocator,
    data: NonNull<u8>,
    len: usize,
}

impl Buffer {
    unsafe fn new(allocator: *const vt::Allocator, len: usize) -> Option<Self> {
        // SAFETY: The caller guarantees the allocator's lifetime. Initialize
        // libghostty-vt's uninitialized buffer before forming a Rust slice.
        let data = NonNull::new(unsafe { vt::ghostty_alloc(allocator, len) })?;
        unsafe { data.as_ptr().write_bytes(0, len) };
        Some(Self {
            allocator,
            data,
            len,
        })
    }

    fn bytes(&mut self) -> &mut [u8] {
        // SAFETY: The allocation is initialized and uniquely owned by self.
        unsafe { slice::from_raw_parts_mut(self.data.as_ptr(), self.len) }
    }
}

impl Drop for Buffer {
    fn drop(&mut self) {
        // SAFETY: Free exactly the allocation taken by Buffer::new.
        unsafe { vt::ghostty_free(self.allocator, self.data.as_ptr(), self.len) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ptr::{null, null_mut};

    fn encode(color: ColorType, depth: BitDepth, data: &[u8]) -> Vec<u8> {
        let mut png = Vec::new();
        let mut encoder = png::Encoder::new(&mut png, 2, 1);
        encoder.set_color(color);
        encoder.set_depth(depth);
        if color == ColorType::Indexed {
            encoder.set_palette(vec![20, 50, 90, 60, 70, 100]);
            encoder.set_trns(vec![0, 137]);
        }
        let mut writer = encoder.write_header().unwrap();
        writer.write_image_data(data).unwrap();
        writer.finish().unwrap();
        png
    }

    #[test]
    fn decoded_buffer_is_rgba_and_uses_ghostty_allocator() {
        for (color, depth, source, expected) in [
            (
                ColorType::Rgb,
                BitDepth::Eight,
                &[1, 2, 3, 4, 5, 6][..],
                [1, 2, 3, 255, 4, 5, 6, 255],
            ),
            (
                ColorType::Rgba,
                BitDepth::Eight,
                &[1, 2, 3, 4, 5, 6, 7, 8],
                [1, 2, 3, 4, 5, 6, 7, 8],
            ),
            (
                ColorType::GrayscaleAlpha,
                BitDepth::Sixteen,
                &[10, 0, 40, 0, 60, 0, 20, 0],
                [10, 10, 10, 40, 60, 60, 60, 20],
            ),
            (
                ColorType::Indexed,
                BitDepth::One,
                &[0b0100_0000],
                [20, 50, 90, 0, 60, 70, 100, 137],
            ),
        ] {
            let source = encode(color, depth, source);
            // SAFETY: A null allocator selects the library's default allocator.
            let image = unsafe { decode(&source, null()) }.unwrap();
            // SAFETY: The guard owns the returned allocation until the check completes.
            let mut pixels = Buffer {
                allocator: null(),
                data: NonNull::new(image.data).unwrap(),
                len: image.data_len,
            };
            assert_eq!((image.width, image.height), (2, 1));
            assert_eq!(pixels.bytes(), expected);
        }
    }

    #[test]
    fn rejects_truncated_png_oversize_header_and_null_input() {
        let png = encode(ColorType::Rgba, BitDepth::Eight, &[0; 8]);
        // Finish before IEND to check errors after pixel allocation, too.
        let truncated = &png[..png.len() - 12];
        // This is a valid PNG header with dimensions beyond the RGBA budget.
        let mut oversize = Vec::new();
        let encoder = png::Encoder::new(&mut oversize, MAX_DIMENSION, MAX_DIMENSION);
        let writer = encoder.write_header().unwrap();
        drop(writer);
        for data in [truncated, &oversize, b"not a PNG"] {
            // SAFETY: A null allocator selects the library's default allocator.
            assert!(unsafe { decode(data, null()) }.is_none());
        }
        // SAFETY: Null input and output are checked before either is dereferenced.
        assert!(!unsafe { decode_png(null_mut(), null(), null(), 0, null_mut()) });
    }
}
