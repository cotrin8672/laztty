//! Entry points for fuzz-only input generation, outside the Rust production gate.

use super::{transfer, wire};

#[doc(hidden)]
pub fn fuzz_orzma_wire(bytes: &[u8]) {
    let _ = wire::parse(bytes);
}

#[doc(hidden)]
pub fn fuzz_orzma_deflate(bytes: &[u8]) {
    let _ = transfer::document(wire::Format::Html, true, bytes.to_vec());
}
