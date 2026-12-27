#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|input: &[u8]| laztty_fuzz::check_session_wire(input));
