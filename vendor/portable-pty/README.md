# portable-pty 0.9.0

This is a laztty-maintained fork of the [crates.io release](https://crates.io/crates/portable-pty/0.9.0)
from [wezterm/pty at f8921727](https://github.com/wezterm/wezterm/tree/f8921727a11b9f8b073e8c24821d72fd41283500/pty).
The original package SHA-256 is `b4a596a2b3d2752d94f51fac2d4a96737b8705dddd311a32b9af47211f08671e`.
See [LICENSE.md](LICENSE.md) for the MIT terms.

The workspace uses the released `src/`, license and normalized manifest, omitting
examples and their development dependencies. Keep these Windows changes when updating.

- `src/cmdbuilder.rs` adds `new_with_application` for an absolute executable and
  an independent first argument. The caller supplies the environment and working
  directory. A missing directory must fail instead of falling back to the home
  directory. Ordinary commands retain the upstream executable search.
- `src/win/psuedocon.rs` passes both buffers to `CreateProcessW` as before.
  Errors omit the command line and working directory. Argument encoding errors
  also omit the offending argument.

To refresh, run `python tools/vendor_crates.py update portable-pty --ref <version>`
(or `python tools/vendor_crates.py check portable-pty` to verify `vendor/portable-pty/`
matches the pinned crates.io release plus `vendor/portable-pty.patch`). Check whether
upstream covers these contracts, then run the following from the workspace root on Windows.

```powershell
cargo test --locked -p laztty-core --test resume_launch --test conpty
cargo build --locked -p laztty-core --example resume_probe
uv run --script tools/check_resume_launch_windows.py target/debug/examples/resume_probe.exe --require-argv0
uv run --script tools/check_resume_launch_windows.py target/debug/examples/resume_probe.exe --require-argv0 --system
```

Both probes require the chosen image, working directory and original argument
vector. The bundled runtime must also deliver all 24 OSC frames. The inbox
runtime may consume unknown OSC messages, so its delivery count is reported separately.
