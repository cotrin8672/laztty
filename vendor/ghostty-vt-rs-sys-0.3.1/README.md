# Ghostty VT bindings and OSC 66 patch

The MIT-licensed `ghostty-vt-rs-sys` 0.3.1 bindings link libghostty-vt
1.0.2 at `573c4a21e02311ae87844af26b6a7a179f82858e`. The build
script checks out that revision and applies `osc66.patch`. The C additions
in `src/lib.rs` match the patched headers. Cargo resolves this crate by path
from both the main workspace and the separate fuzz workspace.

The patch uses Ghostty's OSC parser, Unicode tables, grid and page allocator.
Page-local entries store the text and its dimensions. Occupied cells keep an
entry ID and their offset in the full block, so the same data drives cursor
reports, clipping, scrollback and selection. Rune shapes and rasterizes the
text in the renderer.

To work directly on Ghostty, apply the patch in a checkout of the pinned
revision and set `GHOSTTY_SOURCE_DIR` to that checkout. Run the [build
instructions](../../docs/build.md) with Zig 0.17.1. The ABI test compares
the actual C headers from the build against the Rust declarations.
