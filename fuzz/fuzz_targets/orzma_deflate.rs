#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|input: &[u8]| laztty_core::fuzz_orzma_deflate(input));
