//! Proof-only entry point importing the actual terminal-core module. No Ghostty link is needed.
#![cfg(kani)]
#[path = "../src/orzma_v2"]
mod orzma_v2 {
    mod placeholder;
}
