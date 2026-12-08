#![allow(non_camel_case_types)]
#![allow(non_snake_case)]
#![allow(non_upper_case_globals)]
#![allow(clippy::all)]
#![allow(rustdoc::all)]

mod bindings;

use std::ops::Deref;

pub use bindings::*;

// The rlib contains this native archive. Include its fingerprint in rustc's
// input dependencies so a Rust compiler cache replaces the rlib when Zig
// changes the archive, even if the bindings and the search path stay put.
const _: Option<&str> = option_env!("LAZTTY_GHOSTTY_ARCHIVE_SHA256");

/// Descriptor from the patched Ghostty grid API. Text is borrowed until mutation.
#[repr(C)]
pub struct SizedText {
    pub text: *const u8,
    pub len: usize,
    pub cols: u8,
    pub rows: u8,
    pub x: u8,
    pub y: u8,
    pub numerator: u8,
    pub denominator: u8,
    pub valign: u8,
    pub halign: u8,
    pub text_span: u8,
}

unsafe extern "C" {
    pub fn ghostty_grid_ref_sized_text(
        reference: *const GridRef,
        out: *mut SizedText,
    ) -> Result::Type;
    pub fn ghostty_row_has_sized_text(row: Row) -> bool;
    pub fn ghostty_terminal_set_text_sizing(terminal: Terminal, enabled: bool);
    pub fn ghostty_terminal_used_text_sizing(terminal: Terminal) -> bool;
}

/// Initialize a "sized" FFI object.
#[macro_export]
macro_rules! sized {
    ($ty:ty) => {{
        let mut t = <$ty as ::std::default::Default>::default();
        t.size = ::std::mem::size_of::<$ty>();
        t
    }};
}

impl<S> From<S> for bindings::String
where
    S: Deref<Target = str>,
{
    fn from(value: S) -> Self {
        Self {
            ptr: value.as_ptr(),
            len: value.len(),
        }
    }
}

impl bindings::String {
    /// Borrow the string as raw bytes. A null pointer is treated as an empty
    /// string; the C API does not promise a non-null pointer for zero-length
    /// strings, and `slice::from_raw_parts` requires one even at length zero.
    ///
    /// # Safety
    ///
    /// The caller must uphold that the associated lifetime is valid
    /// with the given context behind the FFI string.
    pub unsafe fn to_bytes<'a>(self) -> &'a [u8] {
        if self.ptr.is_null() {
            return &[];
        }
        // SAFETY: To be upheld by caller
        unsafe { std::slice::from_raw_parts(self.ptr, self.len) }
    }

    /// # Safety
    ///
    /// The caller must uphold that the associated lifetime is valid
    /// with the given context behind the FFI string, and that it contains
    /// valid UTF-8 data.
    pub unsafe fn to_str<'a>(self) -> &'a str {
        // SAFETY: To be upheld by caller
        unsafe { std::str::from_utf8_unchecked(self.to_bytes()) }
    }
}

impl bindings::StyleColor {
    /// The kind of color, as a [`StyleColorTag`](bindings::StyleColorTag) value.
    ///
    /// The C struct keeps the tag in one byte (`tag: u8`), while the `StyleColorTag` constants
    /// are `c_uint`, so compare through this method rather than the field:
    /// `color.kind() == StyleColorTag::RGB`.
    pub fn kind(&self) -> bindings::StyleColorTag::Type {
        self.tag.into()
    }
}

#[cfg(test)]
mod tests {
    use super::bindings;

    #[test]
    fn sized_macro_sets_the_size_field() {
        let colors = crate::sized!(bindings::RenderStateColors);
        assert_eq!(
            colors.size,
            std::mem::size_of::<bindings::RenderStateColors>()
        );
    }

    #[test]
    fn style_color_kind_compares_with_the_tag_constants() {
        let color = bindings::StyleColor {
            tag: bindings::StyleColorTag::RGB as u8,
            ..Default::default()
        };
        assert_eq!(color.kind(), bindings::StyleColorTag::RGB);
    }

    #[test]
    fn ffi_string_round_trips_static_str() {
        let raw = bindings::String::from("ghostty");
        assert_eq!(raw.len, "ghostty".len());
        // SAFETY: The source string is `'static` and valid UTF-8.
        assert_eq!(unsafe { raw.to_str() }, "ghostty");
    }

    #[test]
    fn ffi_string_round_trips_borrowed_string() {
        let owned = String::from("terminal");
        let raw = bindings::String::from(owned.as_str());
        // SAFETY: `owned` outlives the conversion and contains valid UTF-8.
        assert_eq!(unsafe { raw.to_str() }, "terminal");
    }
}
