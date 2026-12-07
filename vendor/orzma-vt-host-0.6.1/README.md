# Orzma WebView host types

This crate supplies the five VT types imported by `orzma_webview_host` at upstream revision `32c3f49e00e9c4cf96bfa41ba1f74a882b3c3a65`. It retains the upstream `InstanceId` parser, placement limits, grid coordinates and all `VtSignal` variants and methods. Ghostty owns the terminal state in laztty. [Orzma v0.6.1](https://github.com/not-elm/orzma/tree/32c3f49e00e9c4cf96bfa41ba1f74a882b3c3a65)

- `src/placement.rs` extracts `InstanceId`, `PlacementSize` and the upstream ID tests. [Placement source](https://github.com/not-elm/orzma/blob/32c3f49e00e9c4cf96bfa41ba1f74a882b3c3a65/crates/orzma_vt/src/placement.rs)
- `src/lib.rs` exposes the host prelude and extracts `ScreenLine` and `GridColumn`. [Coordinate source](https://github.com/not-elm/orzma/blob/32c3f49e00e9c4cf96bfa41ba1f74a882b3c3a65/crates/orzma_vt/src/screen/grid/coords.rs)
- `src/signal.rs` extracts `VtSignal`. [Signal source](https://github.com/not-elm/orzma/blob/32c3f49e00e9c4cf96bfa41ba1f74a882b3c3a65/crates/orzma_vt/src/lib.rs#L346-L416)

Cargo patches the official host's `orzma_vt` dependency to this crate. The full VT pins `unicode-width` to `0.2.0`, while `swc_common` requires `^0.2.1`. [Upstream MIT license](../../tools/Orzma-LICENSE.txt)

When a pinned upstream revision separates the WebView host and its types from the terminal engine, remove the `orzma_vt` entry under `[patch."https://github.com/not-elm/orzma"]` and remove this directory from `workspace.exclude` in the root `Cargo.toml`. In `crates/surface-ipc/Cargo.toml`, replace the local `orzma_vt` path with the upstream types dependency at the same revision as the host. Refresh `Cargo.lock`, build the Windows host and run the Orzma SDK checks.
