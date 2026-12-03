# Local integration patch

Source: crates.io sugarloaf 0.5.32, upstream https://github.com/raphamorim/sugarloaf, published source commit 54f7f9257ba84af84cccfc087fe4be50da6f1ded (package path sugarloaf).
The published crate source, embedded font files and build script are retained. Registry bookkeeping, package lockfile and unused examples are omitted.

The API adaptation adds WgpuGridRenderer::new_from_device(&Device, &Queue, TextureFormat, cols, rows), with the existing WgpuContext constructor delegating to it. This lets laztty retain ownership of its Windows DirectComposition presentation surface. Atlas allocation and GPU grid drawing remain upstream code.

The grid shader's output color conversion now honors GridUniforms::FLAG_DISPLAY_P3. With that flag unset, sRGB palette bytes pass through unchanged for laztty's sRGB DXGI surface; Display P3 outputs retain the upstream primaries conversion. This avoids applying a P3 transform to a surface that is not tagged P3.

Upstream code is MIT licensed (LICENSE). The embedded Cascadia Code fonts retain their SIL OFL 1.1 license under src/font/resources/CascadiaCode/LICENSE. License texts are copied from the upstream repository.
