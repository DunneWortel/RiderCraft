# Vendored crates

Patched copies of two crates.io packages, so that gpui renders through Vulkan
on Windows and Linux. Both are Apache-2.0; the originals are by the gpui authors.
`Cargo.toml` selects them with `[patch.crates-io]`.

## gpui_platform_windows 0.3.0

- The `d3d11` feature is replaced by `vulkan` (default), which uses `gpui_renderer_wgpu`.
- New `src/vulkan.rs`: the graphics session and window renderer on wgpu's Vulkan backend.
- `src/graphics.rs` exports those types, and refuses to compile without `vulkan`.
- `src/window.rs`: the font parameter conversion for Direct3D is gone, and a frame that
  presented nothing is rendered again.
- `src/direct_write.rs`: the font rendering parameters are visible to the new renderer. Subpixel glyphs are
  written as BGRA, the order the wgpu atlas takes. Fonts the application adds are drawn and spaced by
  `HintedFonts` (below); DirectWrite still shapes them, and draws the rest.

## gpui_renderer_wgpu 0.3.0

- The wgpu instance is limited to the Vulkan backend: no OpenGL fallback.
- New `src/hinted_fonts.rs`: FreeType draws the fonts an application adds the way the JetBrains IDEs
  do, with hinted outlines, whole-pixel advances and unfiltered subpixels. `src/cosmic_text_system.rs`
  uses it on Linux.
- `src/shaders.wgsl`, `src/shaders_subpixel.wgsl`: text is blended with a gamma of 1.17, measured from
  Rider, instead of the system's gamma and contrast. `RenderingParameters` is gone.
- Native wgpu features are cut to `std`, `vulkan` and `wgsl`.
- Development dependencies and benchmarks are removed.

Portions of this software are copyright © The FreeType Project (https://freetype.org).
All rights reserved. FreeType is used under the FreeType License.

`tests/text.rs` compares Linux's text with Rider's pixels. For the same check of DirectWrite's side:
`cargo test -p gpui_platform_windows --lib direct_write`.

## Updating

Copy the new release over the directory and apply the changes above again.
Keep both versions in step with the `gpui` version in `Cargo.lock`.
