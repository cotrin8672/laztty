#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|input: &[u8]| laztty_fuzz::check_pane_navigation(input));
